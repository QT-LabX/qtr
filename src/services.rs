use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::config::validate_allowed_path;
use crate::error::{RunnerError, StopKind};
use crate::platform::{open_private_write, resolve_executable, set_private_dir_permissions};
use crate::sanitize::{redact_secrets, sanitize_and_truncate};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per service log cap
const DEFAULT_READINESS_MS: u64 = 5500;

#[derive(Debug, Clone)]
pub struct ServiceSpec {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub rel_cwd: String,
    pub expected_port: Option<u16>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomServicesFile {
    #[serde(default)]
    services: Vec<CustomServiceEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomServiceEntry {
    name: String,
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    expected_port: Option<u16>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl ServiceSpec {
    pub fn command_display(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    Exited(Option<i32>),
    Stopped,
}

#[derive(Debug, Clone)]
pub struct ServiceStatus {
    pub name: String,
    pub command: String,
    pub state: ServiceState,
    pub pid: Option<u32>,
    pub uptime_secs: u64,
    pub detected_urls: Vec<String>,
    pub log_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct StartOutcome {
    pub status: ServiceStatus,
    pub recent_logs: Vec<String>,
    pub ready_probe: String,
}

struct ManagedService {
    spec: ServiceSpec,
    child: Child,
    pid: u32,
    log_path: PathBuf,
    started_at: Instant,
    state: ServiceState,
    detected_urls: Arc<Mutex<Vec<String>>>,
}

impl ManagedService {
    fn refresh_state(&mut self) {
        if self.state != ServiceState::Running {
            return;
        }
        if let Ok(Some(exit)) = self.child.try_wait() {
            self.state = ServiceState::Exited(exit.code());
        }
    }

    fn snapshot(&mut self) -> ServiceStatus {
        self.refresh_state();
        let urls = self
            .detected_urls
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        ServiceStatus {
            name: self.spec.name.clone(),
            command: self.spec.command_display(),
            state: self.state,
            pid: if self.state == ServiceState::Running {
                Some(self.pid)
            } else {
                None
            },
            uptime_secs: self.started_at.elapsed().as_secs(),
            detected_urls: urls,
            log_path: self.log_path.clone(),
        }
    }

    fn terminate(&mut self) {
        self.refresh_state();
        if self.state != ServiceState::Running {
            return;
        }
        crate::platform::terminate_child_tree(&mut self.child, 1500);
        self.state = ServiceState::Stopped;
    }
}

/// Coordinates background dev servers in dedicated Unix process groups, with secret-redacted
/// log capture, startup readiness probing, and automatic cleanup on `Drop`.
pub struct ServiceManager {
    worktree: PathBuf,
    logs_dir: PathBuf,
    catalog: Vec<ServiceSpec>,
    running: BTreeMap<String, ManagedService>,
}

impl ServiceManager {
    pub fn new(worktree: &Path, state_dir: &Path) -> Self {
        let catalog = discover_services(worktree);
        Self {
            worktree: worktree.to_path_buf(),
            logs_dir: state_dir.join("services"),
            catalog,
            running: BTreeMap::new(),
        }
    }

    pub fn refresh_catalog(&mut self) {
        self.catalog = discover_services(&self.worktree);
    }

    pub fn catalog(&self) -> &[ServiceSpec] {
        &self.catalog
    }

    pub fn find_spec(&self, name: &str) -> Option<&ServiceSpec> {
        let needle = name.trim().to_ascii_lowercase();
        self.catalog
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&needle))
    }

    pub fn active_count(&mut self) -> usize {
        let mut count = 0;
        for svc in self.running.values_mut() {
            svc.refresh_state();
            if svc.state == ServiceState::Running {
                count += 1;
            }
        }
        count
    }

    pub fn statuses(&mut self) -> Vec<ServiceStatus> {
        let mut out = Vec::new();
        for svc in self.running.values_mut() {
            out.push(svc.snapshot());
        }
        out
    }

    pub fn get_status(&mut self, name: &str) -> Option<ServiceStatus> {
        let key = self
            .running
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name.trim()))
            .cloned()?;
        self.running.get_mut(&key).map(ManagedService::snapshot)
    }

    /// Starts a catalog service in its own process group (`setsid`), captures redacted logs,
    /// and waits briefly for startup readiness (URL detection, TCP port listen, or early crash).
    pub fn start_service(
        &mut self,
        name: &str,
        readiness_timeout: Option<Duration>,
    ) -> Result<StartOutcome, RunnerError> {
        let spec = self.find_spec(name).cloned().ok_or_else(|| {
            let names: Vec<&str> = self.catalog.iter().map(|s| s.name.as_str()).collect();
            RunnerError::new(
                StopKind::ConfigError,
                format!(
                    "unknown service '{name}' (detected: {})",
                    if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(", ")
                    }
                ),
            )
        })?;

        if let Some(existing) = self.running.get_mut(&spec.name) {
            existing.refresh_state();
            if existing.state == ServiceState::Running {
                let status = existing.snapshot();
                let logs = tail_log_file(&status.log_path, 20);
                return Ok(StartOutcome {
                    status,
                    recent_logs: logs,
                    ready_probe: "already running".to_string(),
                });
            }
        }

        // Fail fast with an actionable suggestion when expected_port is already bound externally.
        if let Some(port) = spec.expected_port
            && tcp_port_open(port)
        {
            let hint = find_next_free_port(port.saturating_add(1))
                .map(|p| format!(" (next free port: {p})"))
                .unwrap_or_default();
            return Err(RunnerError::new(
                StopKind::PreflightFailed,
                format!(
                    "port {port} for service '{}' is already in use by another process{hint}; stop that process or change the service port",
                    spec.name
                ),
            ));
        }

        fs::create_dir_all(&self.logs_dir).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("create services log dir {}: {e}", self.logs_dir.display()),
            )
        })?;
        set_private_dir_permissions(&self.logs_dir);

        let safe_slug: String = spec
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let log_path = self.logs_dir.join(format!("{safe_slug}.log"));
        let log_file = open_private_write(&log_path, true).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("open service log {}: {e}", log_path.display()),
            )
        })?;

        let resolved_program = resolve_executable(&spec.program);
        let mut cmd = Command::new(&resolved_program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(&spec.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Isolate the service into its own process group so stop_service kills the entire child tree.
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = cmd.spawn().map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("failed to start '{}' ({}): {e}", spec.name, spec.program),
            )
        })?;

        let pid = child.id();
        let log_writer = Arc::new(Mutex::new((log_file, 0u64)));
        let detected_urls = Arc::new(Mutex::new(Vec::<String>::new()));

        if let Some(stdout) = child.stdout.take() {
            spawn_log_pump(
                stdout,
                Arc::clone(&log_writer),
                Arc::clone(&detected_urls),
                "",
            );
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_log_pump(
                stderr,
                Arc::clone(&log_writer),
                Arc::clone(&detected_urls),
                "[err] ",
            );
        }

        let managed = ManagedService {
            spec: spec.clone(),
            child,
            pid,
            log_path: log_path.clone(),
            started_at: Instant::now(),
            state: ServiceState::Running,
            detected_urls: Arc::clone(&detected_urls),
        };
        self.running.insert(spec.name.clone(), managed);

        let wait_limit = readiness_timeout.unwrap_or(Duration::from_millis(DEFAULT_READINESS_MS));
        let deadline = Instant::now() + wait_limit;
        let mut ready_probe = "booting in background".to_string();

        while Instant::now() < deadline {
            if let Some(svc) = self.running.get_mut(&spec.name) {
                svc.refresh_state();
                match svc.state {
                    ServiceState::Exited(code) => {
                        ready_probe = format!("exited early (code {code:?})");
                        break;
                    }
                    ServiceState::Stopped => {
                        ready_probe = "stopped".to_string();
                        break;
                    }
                    ServiceState::Running => {
                        let urls = svc
                            .detected_urls
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        if !urls.is_empty() {
                            ready_probe = format!("live at {}", urls[0]);
                            break;
                        }
                        if let Some(port) = spec.expected_port
                            && tcp_port_open(port)
                        {
                            let url = format!("http://127.0.0.1:{port}");
                            if let Ok(mut g) = svc.detected_urls.lock()
                                && !g.iter().any(|u| u == &url)
                            {
                                g.push(url.clone());
                            }
                            ready_probe = format!("port {port} listening ({url})");
                            break;
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(150));
        }

        let status = self
            .running
            .get_mut(&spec.name)
            .expect("inserted service")
            .snapshot();
        let recent_logs = tail_log_file(&log_path, 25);
        Ok(StartOutcome {
            status,
            recent_logs,
            ready_probe,
        })
    }

    /// Stops one service by name, returning true if it was running and stopped.
    pub fn stop_service(&mut self, name: &str) -> Result<bool, RunnerError> {
        let key = self
            .running
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name.trim()))
            .cloned();
        let Some(k) = key else {
            return Ok(false);
        };
        if let Some(svc) = self.running.get_mut(&k) {
            let was_running = {
                svc.refresh_state();
                svc.state == ServiceState::Running
            };
            svc.terminate();
            Ok(was_running)
        } else {
            Ok(false)
        }
    }

    /// Stops all currently running background services cleanly (process-group SIGTERM -> SIGKILL).
    pub fn stop_all(&mut self) -> Vec<String> {
        let mut stopped = Vec::new();
        for (name, svc) in &mut self.running {
            svc.refresh_state();
            if svc.state == ServiceState::Running {
                svc.terminate();
                stopped.push(name.clone());
            }
        }
        stopped
    }

    pub fn tail_logs(
        &self,
        name: &str,
        max_lines: usize,
    ) -> Result<(PathBuf, Vec<String>), RunnerError> {
        let log_path = self
            .running
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name.trim()))
            .map(|(_, s)| s.log_path.clone())
            .ok_or_else(|| {
                RunnerError::new(
                    StopKind::ConfigError,
                    format!("no logs yet for '{name}' (start it first with `/dev start {name}`)"),
                )
            })?;
        Ok((log_path.clone(), tail_log_file(&log_path, max_lines)))
    }

    /// Opens a separate terminal window running read-only live log tailing where supported
    /// (Linux terminals, macOS `Terminal.app`), or returns a safe manual command otherwise.
    pub fn popout_logs(&mut self, name: &str) -> Result<String, RunnerError> {
        let key = self
            .running
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name.trim()))
            .cloned()
            .ok_or_else(|| {
                RunnerError::new(
                    StopKind::ConfigError,
                    format!("service '{name}' has not been started in this session"),
                )
            })?;
        let (log_path, pid_opt) = {
            let svc = self.running.get_mut(&key).unwrap();
            svc.refresh_state();
            (
                svc.log_path.clone(),
                if svc.state == ServiceState::Running {
                    Some(svc.pid)
                } else {
                    None
                },
            )
        };

        let log_str = log_path.display().to_string();

        #[cfg(target_os = "macos")]
        {
            let _ = pid_opt;
            let quoted_path = crate::platform::posix_single_quote(&log_str);
            let shell_cmd = format!("tail -n 80 -f {quoted_path}");
            let script = format!(
                "tell application \"Terminal\" to do script \"{}\"",
                crate::platform::applescript_escape(&shell_cmd)
            );
            if crate::platform::bin_exists_on_path("osascript")
                && Command::new("osascript")
                    .args(["-e", &script])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok()
            {
                return Ok(format!(
                    "Opened live log viewer in macOS `Terminal.app` (log: {log_str})"
                ));
            }
            Ok(format!(
                "Could not open Terminal.app — run manually: tail -n 80 -f {quoted_path}"
            ))
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let has_display = std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var_os("DISPLAY").is_some();
            if !has_display {
                return Ok(format!(
                    "No GUI display detected — run in another terminal: tail -n 80 -f {log_str}"
                ));
            }

            let mut tail_args: Vec<String> =
                vec!["tail".to_string(), "-n".to_string(), "80".to_string()];
            if let Some(pid) = pid_opt {
                tail_args.push(format!("--pid={pid}"));
            }
            tail_args.push("-f".to_string());
            tail_args.push(log_str.clone());

            let candidates: &[(&str, &[&str])] = &[
                ("ptyxis", &["--"]),
                ("gnome-terminal", &["--"]),
                ("konsole", &["-e"]),
                ("xfce4-terminal", &["--"]),
                ("alacritty", &["-e"]),
                ("kitty", &["--"]),
                ("xterm", &["-e"]),
            ];

            for (term, prefix) in candidates {
                if !crate::platform::bin_exists_on_path(term) {
                    continue;
                }
                let mut cmd = Command::new(term);
                cmd.args(*prefix)
                    .args(&tail_args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if cmd.spawn().is_ok() {
                    return Ok(format!(
                        "Opened live log viewer in `{term}` (auto-closes when `{key}` stops; log: {log_str})"
                    ));
                }
            }

            Ok(format!(
                "No supported terminal emulator found — run manually: tail -n 80 -f {log_str}"
            ))
        }

        #[cfg(windows)]
        {
            let _ = pid_opt;
            let quoted = crate::platform::powershell_single_quote(&log_str);
            Ok(format!(
                "Live pop-out on Windows — run in another PowerShell window: Get-Content -LiteralPath {quoted} -Tail 80 -Wait"
            ))
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = pid_opt;
            Ok(format!("Live log file: {log_str}"))
        }
    }

    /// Formats a compact service inventory + live status section for Lead chat prompts.
    pub fn prompt_section(&mut self) -> String {
        let mut lines = Vec::new();
        if self.catalog.is_empty() {
            lines.push("Background Dev Services: none auto-detected in this repo.".to_string());
        } else {
            let list = self
                .catalog
                .iter()
                .map(|s| format!("{} (`{}` in {})", s.name, s.command_display(), s.rel_cwd))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "Detected Background Dev Services (managed by QTR): {list}"
            ));
        }

        let statuses = self.statuses();
        if !statuses.is_empty() {
            lines.push("Active/Recent Managed Services:".to_string());
            for s in statuses {
                let st = match s.state {
                    ServiceState::Running => {
                        format!("RUNNING (pid={:?}, {}s)", s.pid, s.uptime_secs)
                    }
                    ServiceState::Exited(c) => format!("CRASHED/EXITED (code={c:?})"),
                    ServiceState::Stopped => "STOPPED".to_string(),
                };
                let urls = if s.detected_urls.is_empty() {
                    String::new()
                } else {
                    format!(" urls=[{}]", s.detected_urls.join(", "))
                };
                lines.push(format!("- {}: {st}{urls}", s.name));
            }
        }
        lines.join("\n")
    }
}

impl Drop for ServiceManager {
    fn drop(&mut self) {
        let _ = self.stop_all();
    }
}

/// Auto-detects safe runnable dev services from `.qtr/services.toml` (highest precedence),
/// `package.json` (root + `apps/*` + `services/*`, including all `dev:*` / `serve:*` / `start:*`
/// variants), Flutter apps, and `Cargo.toml`.
pub fn discover_services(worktree: &Path) -> Vec<ServiceSpec> {
    let mut specs: Vec<ServiceSpec> = Vec::new();

    // 0. Optional repo-defined custom services (`.qtr/services.toml`) — supports arbitrary stacks.
    collect_custom_services(worktree, &mut specs);

    // 1. Root package.json
    collect_npm_service(worktree, ".", None, &mut specs);

    // 2. Monorepo sub-apps under `apps/*` and `services/*` (sorted for deterministic ordering)
    for parent in ["apps", "services"] {
        let parent_dir = worktree.join(parent);
        let Ok(rd) = fs::read_dir(&parent_dir) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for dir in subdirs {
            let Some(folder) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if folder.starts_with('.') || folder == "node_modules" {
                continue;
            }
            let rel = format!("{parent}/{folder}");
            collect_npm_service(&dir, &rel, Some(folder), &mut specs);

            // Flutter app detection (`apps/mobile/pubspec.yaml` -> Chrome dev preview)
            if dir.join("pubspec.yaml").exists() && !specs.iter().any(|s| s.name == folder) {
                specs.push(ServiceSpec {
                    name: format!("{folder}-web"),
                    program: "flutter".to_string(),
                    args: vec!["run".to_string(), "-d".to_string(), "chrome".to_string()],
                    cwd: dir,
                    rel_cwd: rel,
                    expected_port: None,
                    env: BTreeMap::new(),
                });
            }
        }
    }

    // 3. Standalone Rust binary repo (only if no npm/custom services were detected)
    if specs.is_empty() && worktree.join("Cargo.toml").exists() {
        specs.push(ServiceSpec {
            name: "cargo-run".to_string(),
            program: "cargo".to_string(),
            args: vec!["run".to_string()],
            cwd: worktree.to_path_buf(),
            rel_cwd: ".".to_string(),
            expected_port: None,
            env: BTreeMap::new(),
        });
    }

    specs
}

fn collect_custom_services(worktree: &Path, out: &mut Vec<ServiceSpec>) {
    let manifest = worktree.join(".qtr").join("services.toml");
    let Ok(raw) = fs::read_to_string(&manifest) else {
        return;
    };
    let Ok(parsed) = toml::from_str::<CustomServicesFile>(&raw) else {
        return;
    };
    for entry in parsed.services {
        let name = entry.name.trim().to_string();
        let program = entry.program.trim().to_string();
        if name.is_empty()
            || program.is_empty()
            || out.iter().any(|s| s.name.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        let (cwd, rel_cwd) = match entry
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None | Some(".") => (worktree.to_path_buf(), ".".to_string()),
            Some(rel) => {
                if validate_allowed_path(rel, &name).is_err() {
                    continue;
                }
                let abs = worktree.join(rel);
                if !abs.is_dir() {
                    continue;
                }
                (abs, rel.replace('\\', "/"))
            }
        };
        out.push(ServiceSpec {
            name,
            program,
            args: entry.args,
            cwd,
            rel_cwd,
            expected_port: entry.expected_port,
            env: entry.env,
        });
    }
}

fn is_runnable_variant_script(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower == "start:prod" || lower == "start:production" {
        return false;
    }
    lower.starts_with("dev:") || lower.starts_with("serve:") || lower.starts_with("start:")
}

fn collect_npm_service(
    dir: &Path,
    rel_cwd: &str,
    preferred_name: Option<&str>,
    out: &mut Vec<ServiceSpec>,
) {
    let pkg_path = dir.join("package.json");
    let Ok(raw) = fs::read_to_string(&pkg_path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(scripts) = val.get("scripts").and_then(Value::as_object) else {
        return;
    };

    let primary_script = ["dev", "start:dev", "serve", "start"]
        .into_iter()
        .find(|s| scripts.get(*s).and_then(Value::as_str).is_some());

    if let Some(script_name) = primary_script {
        let service_name = preferred_name
            .map(|s| s.to_string())
            .unwrap_or_else(|| "dev".to_string());
        if !out.iter().any(|s| s.name == service_name) {
            let script_cmd = scripts
                .get(script_name)
                .and_then(Value::as_str)
                .unwrap_or("");
            let expected_port = infer_expected_port(&service_name, script_cmd);
            out.push(ServiceSpec {
                name: service_name,
                program: "npm".to_string(),
                args: vec!["run".to_string(), script_name.to_string()],
                cwd: dir.to_path_buf(),
                rel_cwd: rel_cwd.to_string(),
                expected_port,
                env: BTreeMap::new(),
            });
        }
    }

    // Also register every additional runnable dev/serve/start variant (e.g. `dev:synthetic`,
    // `dev:demo`, `dev:live`) as `<folder>:<script>` so Lead and `/dev start` can launch them!
    let mut variant_keys: Vec<&str> = scripts
        .iter()
        .filter_map(|(k, v)| {
            v.as_str()?;
            if Some(k.as_str()) == primary_script {
                return None;
            }
            is_runnable_variant_script(k).then_some(k.as_str())
        })
        .collect();
    variant_keys.sort();

    for script_name in variant_keys {
        let service_name = match preferred_name {
            Some(prefix) => format!("{prefix}:{script_name}"),
            None => script_name.to_string(),
        };
        if out.iter().any(|s| s.name == service_name) {
            continue;
        }
        let script_cmd = scripts
            .get(script_name)
            .and_then(Value::as_str)
            .unwrap_or("");
        let expected_port = infer_expected_port(&service_name, script_cmd);
        out.push(ServiceSpec {
            name: service_name,
            program: "npm".to_string(),
            args: vec!["run".to_string(), script_name.to_string()],
            cwd: dir.to_path_buf(),
            rel_cwd: rel_cwd.to_string(),
            expected_port,
            env: BTreeMap::new(),
        });
    }
}

fn infer_expected_port(name: &str, script_cmd: &str) -> Option<u16> {
    // Check explicit `--port NNNN`, `-p NNNN`, or `PORT=NNNN` in script definition
    let tokens: Vec<&str> = script_cmd.split_whitespace().collect();
    for tok in &tokens {
        if let Some(raw_port) = tok.strip_prefix("PORT=")
            && let Ok(port) = raw_port.parse::<u16>()
            && port >= 1024
        {
            return Some(port);
        }
    }
    for pair in tokens.windows(2) {
        if matches!(pair[0], "--port" | "-p")
            && let Ok(port) = pair[1].parse::<u16>()
            && port >= 1024
        {
            return Some(port);
        }
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("frontend") || lower.contains("web") {
        Some(3000)
    } else if lower.contains("backend") || lower.contains("api") {
        Some(3001)
    } else {
        None
    }
}

fn spawn_log_pump<R: std::io::Read + Send + 'static>(
    reader: R,
    log_writer: Arc<Mutex<(File, u64)>>,
    detected_urls: Arc<Mutex<Vec<String>>>,
    prefix: &'static str,
) {
    thread::spawn(move || {
        let mut buf = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match buf.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let clean = redact_secrets(&line);
                    for url in extract_local_urls(&clean) {
                        if let Ok(mut g) = detected_urls.lock()
                            && !g.iter().any(|u| u == &url)
                            && g.len() < 6
                        {
                            g.push(url);
                        }
                    }
                    if let Ok(mut guard) = log_writer.lock() {
                        let (ref mut file, ref mut bytes) = *guard;
                        if *bytes < MAX_LOG_BYTES {
                            let formatted = format!("{prefix}{clean}");
                            if file.write_all(formatted.as_bytes()).is_ok() {
                                *bytes += formatted.len() as u64;
                                let _ = file.flush();
                            }
                        }
                    }
                }
            }
        }
    });
}

fn extract_local_urls(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    for raw in line.split_whitespace() {
        // Strip ANSI escape codes & surrounding punctuation
        let stripped = strip_ansi_simple(raw);
        let tok = stripped.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';' | '"' | '\''
            )
        });
        let lower = tok.to_ascii_lowercase();
        if (lower.starts_with("http://localhost:")
            || lower.starts_with("http://127.0.0.1:")
            || lower.starts_with("http://0.0.0.0:")
            || lower.starts_with("https://localhost:"))
            && !found.iter().any(|u| u == tok)
        {
            found.push(tok.to_string());
        }
    }
    found
}

fn strip_ansi_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn tcp_port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

pub fn tail_log_file(path: &Path, max_lines: usize) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let all: Vec<&str> = raw.lines().collect();
    let start = all.len().saturating_sub(max_lines);
    all[start..]
        .iter()
        .map(|l| sanitize_and_truncate(l, 240))
        .collect()
}

/// Finds the first available loopback TCP port starting at `start` (checks up to 32 ports).
pub fn find_next_free_port(start: u16) -> Option<u16> {
    (start..=start.saturating_add(31)).find(|&p| !tcp_port_open(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn discovers_root_and_monorepo_services() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-svc-disc-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("apps/frontend")).unwrap();
        fs::create_dir_all(dir.join("apps/backend")).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{"scripts":{"dev":"turbo run dev"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("apps/frontend/package.json"),
            r#"{"scripts":{"dev":"vite --port 5173"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("apps/backend/package.json"),
            r#"{"scripts":{"start:dev":"nest start --watch"}}"#,
        )
        .unwrap();

        let svcs = discover_services(&dir);
        let names: Vec<&str> = svcs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["dev", "backend", "frontend"]);
        assert_eq!(svcs[2].expected_port, Some(5173));
        assert_eq!(svcs[1].args, vec!["run", "start:dev"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_dev_variants_services_dir_and_custom_services_toml() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-svc-variants-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("apps/enterprise-api")).unwrap();
        fs::create_dir_all(dir.join("services/worker")).unwrap();
        fs::create_dir_all(dir.join(".qtr")).unwrap();

        fs::write(
            dir.join("apps/enterprise-api/package.json"),
            r#"{"scripts":{"start":"node dist/main.js","start:prod":"node dist/live-main.js","dev:synthetic":"PORT=4310 node scripts/dev-synthetic-e2e.cjs"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("services/worker/package.json"),
            r#"{"scripts":{"dev":"node worker.js"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join(".qtr/services.toml"),
            r#"
[[services]]
name = "custom-api"
program = "python3"
args = ["-m", "http.server", "8080"]
cwd = "services/worker"
expected_port = 8080

[[services]]
name = "bad-escape"
program = "sh"
cwd = "../outside"
"#,
        )
        .unwrap();

        let svcs = discover_services(&dir);
        let names: Vec<&str> = svcs.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"custom-api"), "names: {names:?}");
        assert!(
            !names.contains(&"bad-escape"),
            "path escape must be ignored"
        );
        assert!(names.contains(&"enterprise-api"));
        assert!(names.contains(&"enterprise-api:dev:synthetic"));
        assert!(!names.contains(&"enterprise-api:start:prod"));
        assert!(names.contains(&"worker"));

        let syn = svcs
            .iter()
            .find(|s| s.name == "enterprise-api:dev:synthetic")
            .unwrap();
        assert_eq!(syn.expected_port, Some(4310));
        assert_eq!(syn.args, vec!["run", "dev:synthetic"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn service_manager_starts_detects_url_redacts_logs_and_stops_cleanly() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "qtr-svc-run-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = root.join("repo");
        let state = root.join("state");
        fs::create_dir_all(&repo).unwrap();

        let mut mgr = ServiceManager::new(&repo, &state);
        // Inject a synthetic fast background server script (echoes URL + secret, sleeps until SIGTERM).
        let script = root.join("fake-srv.sh");
        fs::write(
            &script,
            "#!/usr/bin/env bash\necho 'Server listening at http://127.0.0.1:43210'\necho 'api_key=sk-1234567890abcdef1234567890'\nsleep 30\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        mgr.catalog.push(ServiceSpec {
            name: "web".to_string(),
            program: script.display().to_string(),
            args: vec![],
            cwd: repo.clone(),
            rel_cwd: ".".to_string(),
            expected_port: None,
            env: BTreeMap::new(),
        });

        let started = mgr
            .start_service("web", Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(started.status.state, ServiceState::Running);
        assert!(
            started
                .status
                .detected_urls
                .contains(&"http://127.0.0.1:43210".to_string()),
            "expected detected URL: {:?}",
            started.status.detected_urls
        );
        let log_raw = fs::read_to_string(&started.status.log_path).unwrap();
        assert!(!log_raw.contains("sk-1234567890"));
        assert!(log_raw.contains("REDACTED"));

        let stopped = mgr.stop_all();
        assert_eq!(stopped, vec!["web"]);
        assert_eq!(mgr.active_count(), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn port_conflict_returns_error_with_next_free_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let next = find_next_free_port(port).unwrap();
        assert_ne!(next, port);

        let root = std::env::temp_dir().join(format!(
            "qtr-port-conflict-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        let qtr_dir = root.join(".qtr");
        fs::create_dir_all(&qtr_dir).unwrap();
        fs::write(
            qtr_dir.join("services.toml"),
            format!(
                r#"
[[services]]
name = "api"
program = "echo"
args = ["hi"]
expected_port = {port}
"#
            ),
        )
        .unwrap();
        let mut mgr = ServiceManager::new(&root, &root.join("state"));
        let err = mgr.start_service("api", None).unwrap_err();
        assert!(err.message.contains("already in use"));
        assert!(err.message.contains("next free port"));

        drop(listener);
        let _ = fs::remove_dir_all(&root);
    }
}
