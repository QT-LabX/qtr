use std::io::{IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{RunnerError, StopKind};
use crate::sanitize::sanitize_and_truncate;
use crate::ui::{AgentRole, Ui};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

const MAX_CAPTURE_BYTES: usize = 256 * 1024;

#[cfg(unix)]
extern "C" fn handle_signal(_sig: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    #[cfg(unix)]
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

pub fn clear_interrupted() {
    INTERRUPTED.store(false, Ordering::SeqCst);
}

#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractedTokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub total: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct LiveIndicator {
    pub ui: Ui,
    pub role: AgentRole,
    pub model: String,
    pub initial_activity: String,
}

pub fn run_command_bounded(
    program: &str,
    args: &[String],
    cwd: &Path,
    stdin_payload: Option<&str>,
    timeout: Duration,
) -> Result<ProcessOutput, RunnerError> {
    run_command_inner(program, args, cwd, stdin_payload, timeout, None, None)
}

pub fn run_command_cancellable(
    program: &str,
    args: &[String],
    cwd: &Path,
    stdin_payload: Option<&str>,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<ProcessOutput, RunnerError> {
    run_command_inner(
        program,
        args,
        cwd,
        stdin_payload,
        timeout,
        None,
        Some(cancel),
    )
}

pub fn run_command_live(
    program: &str,
    args: &[String],
    cwd: &Path,
    stdin_payload: Option<&str>,
    timeout: Duration,
    live: LiveIndicator,
) -> Result<ProcessOutput, RunnerError> {
    run_command_inner(program, args, cwd, stdin_payload, timeout, Some(live), None)
}

fn run_command_inner(
    program: &str,
    args: &[String],
    cwd: &Path,
    stdin_payload: Option<&str>,
    timeout: Duration,
    live: Option<LiveIndicator>,
    cancel: Option<&AtomicBool>,
) -> Result<ProcessOutput, RunnerError> {
    if is_interrupted() || cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(RunnerError::new(
            StopKind::Interrupted,
            "interrupted before starting child process",
        ));
    }

    let start = Instant::now();
    let resolved_program = crate::platform::resolve_executable(program);
    let mut cmd = Command::new(&resolved_program);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);

    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd.spawn().map_err(|e| {
        RunnerError::new(
            StopKind::ModelFailed,
            format!("failed to spawn '{program}': {e}"),
        )
    })?;

    if let Some(payload) = stdin_payload
        && let Some(mut stdin) = child.stdin.take()
    {
        let payload = payload.as_bytes().to_vec();
        thread::spawn(move || {
            let _ = stdin.write_all(&payload);
            let _ = stdin.flush();
        });
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let activity_state = live
        .as_ref()
        .map(|l| Arc::new(Mutex::new(l.initial_activity.clone())));
    let last_activity_ms = Arc::new(AtomicU64::new(0));

    let stdout_state = activity_state.clone();
    let stdout_hb = Arc::clone(&last_activity_ms);
    let stdout_handle = thread::spawn(move || {
        read_bounded(
            stdout_pipe,
            MAX_CAPTURE_BYTES,
            stdout_state,
            stdout_hb,
            start,
        )
    });
    let stderr_hb = Arc::clone(&last_activity_ms);
    let stderr_handle =
        thread::spawn(move || read_bounded(stderr_pipe, MAX_CAPTURE_BYTES, None, stderr_hb, start));

    let status = wait_with_timeout(
        &mut child,
        timeout,
        start,
        program,
        live.as_ref(),
        activity_state.as_ref(),
        &last_activity_ms,
        cancel,
    )?;

    while !stdout_handle.is_finished() || !stderr_handle.is_finished() {
        if start.elapsed() >= timeout
            || is_interrupted()
            || cancel.is_some_and(|c| c.load(Ordering::SeqCst))
        {
            return Err(RunnerError::new(
                StopKind::Timeout,
                format!("'{program}' output did not close before timeout"),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();

    Ok(ProcessOutput {
        exit_code: status.code(),
        stdout,
        stderr,
        elapsed: start.elapsed(),
    })
}

#[allow(clippy::too_many_arguments)]
fn wait_with_timeout(
    child: &mut Child,
    timeout: Duration,
    start: Instant,
    program: &str,
    live: Option<&LiveIndicator>,
    activity_state: Option<&Arc<Mutex<String>>>,
    last_activity_ms: &AtomicU64,
    cancel: Option<&AtomicBool>,
) -> Result<std::process::ExitStatus, RunnerError> {
    let is_tty = std::io::stdout().is_terminal();
    let mut frame: usize = 0;
    let mut last_draw = Instant::now() - Duration::from_secs(1);

    if let Some(ind) = live
        && !is_tty
    {
        println!(
            "{}",
            ind.ui
                .format_spinner(ind.role, &ind.model, &ind.initial_activity, 0, 0.0)
        );
    }

    loop {
        if is_interrupted() || cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            clear_spinner_line(live.is_some() && is_tty);
            terminate_process_group(child);
            return Err(RunnerError::new(
                StopKind::Interrupted,
                format!("interrupted while running '{program}'; child process group stopped"),
            ));
        }

        if let Some(ind) = live
            && is_tty
            && last_draw.elapsed() >= Duration::from_millis(80)
        {
            let activity = activity_state
                .and_then(|s| s.lock().ok().map(|g| g.clone()))
                .unwrap_or_else(|| ind.initial_activity.clone());
            let line = ind.ui.format_spinner(
                ind.role,
                &ind.model,
                &activity,
                frame,
                start.elapsed().as_secs_f64(),
            );
            print!("\r\x1b[2K{line}");
            let _ = std::io::stdout().flush();
            frame = frame.wrapping_add(1);
            last_draw = Instant::now();
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                clear_spinner_line(live.is_some() && is_tty);
                return Ok(status);
            }
            Ok(None) => {
                // The command deadline applies even when the child keeps producing output.
                let elapsed_ms = start.elapsed().as_millis() as u64;
                let idle_ms = elapsed_ms.saturating_sub(last_activity_ms.load(Ordering::Relaxed));
                if start.elapsed() >= timeout || idle_ms >= timeout.as_millis() as u64 {
                    clear_spinner_line(live.is_some() && is_tty);
                    terminate_process_group(child);
                    return Err(RunnerError::new(
                        StopKind::Timeout,
                        format!(
                            "'{program}' exceeded timeout of {}s; child process group terminated",
                            timeout.as_secs()
                        ),
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                clear_spinner_line(live.is_some() && is_tty);
                terminate_process_group(child);
                return Err(RunnerError::new(
                    StopKind::ModelFailed,
                    format!("error waiting for '{program}': {e}"),
                ));
            }
        }
    }
}

fn clear_spinner_line(active: bool) {
    if active {
        print!("\r\x1b[2K");
        let _ = std::io::stdout().flush();
    }
}

fn terminate_process_group(child: &mut Child) {
    crate::platform::terminate_child_tree(child, 2000);
}

fn read_bounded<R: Read>(
    pipe: Option<R>,
    max_bytes: usize,
    activity_state: Option<Arc<Mutex<String>>>,
    last_activity_ms: Arc<AtomicU64>,
    start: Instant,
) -> String {
    let Some(mut reader) = pipe else {
        return String::new();
    };
    let mut collected = Vec::new();
    let mut line_buf = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                last_activity_ms.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
                if collected.len() < max_bytes {
                    let take = (max_bytes - collected.len()).min(n);
                    collected.extend_from_slice(&buf[..take]);
                }
                if let Some(ref state) = activity_state {
                    for &b in &buf[..n] {
                        if b == b'\n' {
                            if let Ok(line) = std::str::from_utf8(&line_buf)
                                && let Some(label) = detect_live_activity(line)
                                && let Ok(mut guard) = state.lock()
                            {
                                *guard = label;
                            }
                            line_buf.clear();
                        } else if line_buf.len() < 4096 {
                            line_buf.push(b);
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&collected).to_string()
}

/// Detects genuine phase/activity labels emitted by CLI JSONL events without inventing state.
pub fn detect_live_activity(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val = serde_json::from_str::<Value>(trimmed).ok()?;
    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    let item_type = val
        .get("item")
        .and_then(|i| i.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let combined = format!("{ev_type} {item_type}").to_ascii_lowercase();
    if combined.contains("reason") || combined.contains("think") {
        Some("thinking…".to_string())
    } else if combined.contains("command")
        || combined.contains("shell")
        || combined.contains("exec")
    {
        Some("running tool…".to_string())
    } else if combined.contains("patch") || combined.contains("edit") || combined.contains("write")
    {
        Some("editing files…".to_string())
    } else if combined.contains("agent_message") || combined.contains("last_message") {
        Some("drafting response…".to_string())
    } else if combined.contains("turn.started") {
        Some("thinking…".to_string())
    } else if combined.contains("turn.completed") {
        Some("finalizing…".to_string())
    } else {
        None
    }
}

pub fn looks_like_permission_failure(stdout: &str, stderr: &str) -> bool {
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    let needles = [
        "permission denied",
        "operation not permitted",
        "sandbox denied",
        "approval required",
        "approval denied",
        "eacces",
        "eperm",
        "read-only file system",
    ];
    needles.iter().any(|n| combined.contains(n))
}

pub fn check_model_exit(role: &str, out: &ProcessOutput) -> Result<(), RunnerError> {
    if out.exit_code == Some(0) {
        return Ok(());
    }
    let snippet = sanitize_and_truncate(
        if out.stderr.trim().is_empty() {
            &out.stdout
        } else {
            &out.stderr
        },
        400,
    );
    if looks_like_permission_failure(&out.stdout, &out.stderr) {
        return Err(RunnerError::new(
            StopKind::PermissionDenied,
            format!(
                "{role} failed with permission/sandbox error (exit {:?}): {}",
                out.exit_code,
                snippet.trim()
            ),
        ));
    }
    Err(RunnerError::new(
        StopKind::ModelFailed,
        format!("{role} exited with {:?}: {}", out.exit_code, snippet.trim()),
    ))
}

/// Extracts reported token counts and optional last assistant message from Codex `--json` JSONL output.
pub fn parse_codex_jsonl(stdout: &str) -> (Option<String>, ExtractedTokens) {
    let mut last_message: Option<String> = None;
    let mut tokens = ExtractedTokens::default();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        // Token usage may appear in turn.completed or top-level usage fields.
        if let Some(usage) = val.get("usage") {
            merge_usage_object(usage, &mut tokens);
        }

        // Capture last agent_message text as fallback if -o file was not populated.
        if let Some(item) = val.get("item")
            && item.get("type").and_then(Value::as_str) == Some("agent_message")
            && let Some(text) = item.get("text").and_then(Value::as_str)
        {
            last_message = Some(text.to_string());
        } else if val.get("type").and_then(Value::as_str) == Some("last_message")
            && let Some(text) = val.get("text").and_then(Value::as_str)
        {
            last_message = Some(text.to_string());
        }
    }

    (last_message, tokens)
}

#[derive(Debug, Clone)]
pub struct AgyPayload {
    pub json: String,
    pub tokens: ExtractedTokens,
    pub conversation_id: Option<String>,
    #[allow(dead_code)]
    pub denied_actions: Vec<String>,
}

/// Extracts the structured payload string, optional reported tokens, optional `conversation_id`,
/// and any `denied_actions` from AGY `--output-format json`.
pub fn extract_agy_json_payload(stdout: &str) -> Result<AgyPayload, RunnerError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            "AGY returned empty stdout",
        ));
    }

    let val: Value = serde_json::from_str(trimmed).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("AGY stdout is not valid JSON: {e}"),
        )
    })?;

    let mut tokens = ExtractedTokens::default();
    if let Some(usage) = val.get("usage") {
        merge_usage_object(usage, &mut tokens);
    }

    let conversation_id = val
        .get("conversation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let denied = extract_denied_actions(&val);

    let wrap = |json: String| AgyPayload {
        json,
        tokens: tokens.clone(),
        conversation_id: conversation_id.clone(),
        denied_actions: denied.clone(),
    };

    // Support direct schema object OR standard CLI wrapper objects (`structured_output` / `result` / `response`).
    if let Some(structured) = val.get("structured_output") {
        if structured.is_string() {
            let s = structured.as_str().unwrap().to_string();
            if s.trim().is_empty() && !denied.is_empty() {
                return Err(RunnerError::new(
                    StopKind::PermissionDenied,
                    format!("AGY action denied: {}", denied.join(", ")),
                ));
            }
            return Ok(wrap(s));
        }
        return Ok(wrap(structured.to_string()));
    }
    if val.get("milestone_id").is_some() {
        return Ok(wrap(val.to_string()));
    }
    if let Some(res) = val.get("result") {
        if let Some(s) = res.as_str() {
            if s.trim().is_empty() && !denied.is_empty() {
                return Err(RunnerError::new(
                    StopKind::PermissionDenied,
                    format!("AGY action denied: {}", denied.join(", ")),
                ));
            }
            return Ok(wrap(s.to_string()));
        }
        if res.is_object() {
            return Ok(wrap(res.to_string()));
        }
    }
    if let Some(resp) = val.get("response") {
        if let Some(s) = resp.as_str() {
            if s.trim().is_empty() && !denied.is_empty() {
                return Err(RunnerError::new(
                    StopKind::PermissionDenied,
                    format!("AGY action denied: {}", denied.join(", ")),
                ));
            }
            return Ok(wrap(s.to_string()));
        }
        if resp.is_object() {
            return Ok(wrap(resp.to_string()));
        }
    }

    if !denied.is_empty() {
        return Err(RunnerError::new(
            StopKind::PermissionDenied,
            format!("AGY action denied: {}", denied.join(", ")),
        ));
    }

    Err(RunnerError::new(
        StopKind::InvalidModelOutput,
        "AGY JSON output did not contain structured_output, milestone_id, result, or response",
    ))
}

/// Extracts human-readable names of actions denied by AGY's permission layer (`denied_actions`).
pub fn extract_denied_actions(val: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = val.get("denied_actions").and_then(Value::as_array) {
        for item in arr {
            if let Some(name) = item
                .get("display_name")
                .or_else(|| item.get("action"))
                .and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                out.push(sanitize_and_truncate(name.trim(), 48));
            }
        }
    }
    out
}

fn merge_usage_object(usage: &Value, tokens: &mut ExtractedTokens) {
    if let Some(v) = usage.get("input_tokens").and_then(Value::as_u64) {
        tokens.input = Some(tokens.input.unwrap_or(0) + v);
    }
    if let Some(v) = usage.get("output_tokens").and_then(Value::as_u64) {
        tokens.output = Some(tokens.output.unwrap_or(0) + v);
    }
    if let Some(v) = usage.get("total_tokens").and_then(Value::as_u64) {
        tokens.total = Some(tokens.total.unwrap_or(0) + v);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn timeout_applies_to_active_output_and_blocked_stdin() {
        use super::*;
        let args = vec![
            "-c".to_string(),
            "while :; do printf x; sleep 0.02; done".to_string(),
        ];
        let start = Instant::now();
        let result = run_command_bounded(
            "sh",
            &args,
            Path::new("."),
            Some(&"x".repeat(2_000_000)),
            Duration::from_millis(200),
        );
        assert!(matches!(
            result,
            Err(RunnerError {
                kind: StopKind::Timeout,
                ..
            })
        ));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    use super::*;

    #[test]
    fn detects_real_jsonl_activity_states() {
        assert_eq!(
            detect_live_activity(r#"{"type":"reasoning","summary":"check"}"#).as_deref(),
            Some("thinking…")
        );
        assert_eq!(
            detect_live_activity(r#"{"type":"item.started","item":{"type":"command_execution"}}"#)
                .as_deref(),
            Some("running tool…")
        );
        assert_eq!(
            detect_live_activity(r#"{"type":"agent_message","text":"ok"}"#).as_deref(),
            Some("drafting response…")
        );
        assert_eq!(detect_live_activity("not json"), None);
    }
}

#[derive(Debug, Clone)]
pub struct CliProbe {
    pub available: bool,
    pub version: Option<String>,
    pub detail: Option<String>,
}

/// Checks whether a local CLI executable is installed and reports `--version`.
/// Makes zero network or model calls.
pub fn probe_cli_version(bin: &str) -> CliProbe {
    let args = vec!["--version".to_string()];
    let cwd = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
    match run_command_bounded(bin, &args, &cwd, None, Duration::from_secs(3)) {
        Ok(out) if out.exit_code == Some(0) => {
            let ver = out
                .stdout
                .lines()
                .chain(out.stderr.lines())
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(|s| sanitize_and_truncate(s, 48));
            CliProbe {
                available: true,
                version: ver,
                detail: None,
            }
        }
        Ok(out) => CliProbe {
            available: false,
            version: None,
            detail: Some(format!("exit {:?}", out.exit_code)),
        },
        Err(e) => CliProbe {
            available: false,
            version: None,
            detail: Some(sanitize_and_truncate(&e.message, 64)),
        },
    }
}
