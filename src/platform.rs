use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// Restricts a directory to owner-only permissions (`0700`) on Unix; no-op elsewhere.
pub fn set_private_dir_permissions(dir: &Path) {
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// Opens a file for writing with owner-only permissions (`0600`) on Unix.
pub fn open_private_write(path: &Path, truncate: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if truncate {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Atomically creates a brand-new lock file with owner-only permissions (`0600`) on Unix.
pub fn open_private_create_new(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Returns the user's home directory across Unix (`HOME`) and Windows (`USERPROFILE`, etc.).
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(p));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Returns the base directory for QTR repo-external state (`checkpoint`, `memory.json`, logs).
pub fn state_base_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|h| h.join(".local").join("state")))
            .unwrap_or_else(std::env::temp_dir)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|h| h.join(".local/state")))
            .unwrap_or_else(std::env::temp_dir)
    }
}

/// Returns the base directory for QTR user configuration and user-installed skills.
pub fn config_base_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(appdata));
        }
        home_dir().map(|h| h.join(".config"))
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg));
        }
        home_dir().map(|h| h.join(".config"))
    }
}

/// Checks whether a binary exists on `PATH` (including `PATHEXT` shims on Windows).
#[cfg_attr(windows, allow(dead_code))]
pub fn bin_exists_on_path(bin: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    #[cfg(windows)]
    let exts: Vec<String> = {
        let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        raw.split(';')
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_lowercase())
            .collect()
    };

    for dir in std::env::split_paths(&paths) {
        let direct = dir.join(bin);
        if direct.is_file() {
            return true;
        }
        #[cfg(windows)]
        if direct.extension().is_none() {
            for ext in &exts {
                if dir.join(format!("{bin}{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

/// Resolves Windows `.cmd` / `.bat` / `.exe` shims on `PATH` so tools installed via npm/pub
/// spawn cleanly with `std::process::Command`. Pass-through on Unix.
pub fn resolve_executable(program: &str) -> String {
    #[cfg(windows)]
    {
        let p = Path::new(program);
        if p.components().count() > 1 || p.extension().is_some() {
            return program.to_string();
        }
        if let Some(paths) = std::env::var_os("PATH") {
            let exts: Vec<String> = std::env::var("PATHEXT")
                .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string())
                .split(';')
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();
            for dir in std::env::split_paths(&paths) {
                let direct = dir.join(program);
                if direct.is_file() {
                    return direct.to_string_lossy().into_owned();
                }
                for ext in &exts {
                    let candidate = dir.join(format!("{program}{ext}"));
                    if candidate.is_file() {
                        return candidate.to_string_lossy().into_owned();
                    }
                }
            }
        }
        match program {
            "npm" => "npm.cmd".to_string(),
            "npx" => "npx.cmd".to_string(),
            "pnpm" => "pnpm.cmd".to_string(),
            "yarn" => "yarn.cmd".to_string(),
            "flutter" => "flutter.bat".to_string(),
            _ => program.to_string(),
        }
    }
    #[cfg(not(windows))]
    {
        program.to_string()
    }
}

/// Queries live terminal width via `TIOCGWINSZ` on Unix; returns `None` on non-Unix
/// so callers fall back cleanly to `COLUMNS` or the default width.
pub fn term_width_from_os(is_tty: bool) -> Option<usize> {
    #[cfg(unix)]
    {
        use std::mem::MaybeUninit;
        use std::os::unix::io::AsRawFd;

        if !is_tty {
            return None;
        }
        let mut ws = MaybeUninit::<libc::winsize>::zeroed();
        let rc =
            unsafe { libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, ws.as_mut_ptr()) };
        if rc == 0 {
            let c = unsafe { ws.assume_init() }.ws_col as usize;
            (c >= 20).then_some(c)
        } else {
            None
        }
    }
    #[cfg(not(unix))]
    {
        let _ = is_tty;
        None
    }
}

/// Escapes a string as a single-quoted POSIX shell literal (safe for paths with spaces/quotes).
#[cfg(any(target_os = "macos", test))]
pub fn posix_single_quote(s: &str) -> String {
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Escapes a string for embedding inside a double-quoted AppleScript string literal.
#[cfg(any(target_os = "macos", test))]
pub fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Escapes a string as a single-quoted PowerShell literal (`'` -> `''`).
#[cfg(any(windows, test))]
pub fn powershell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Reports whether a process id is alive. `None` means "cannot tell" (e.g. native Windows,
/// where we deliberately avoid guessing) so callers must fail closed.
pub fn process_alive(pid: u32) -> Option<bool> {
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 {
            return None;
        }
        // SAFETY: `kill(pid, 0)` performs only existence/permission checks and sends no signal.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return Some(true);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(code) if code == libc::ESRCH => Some(false),
            Some(code) if code == libc::EPERM => Some(true),
            _ => None,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Terminates a child process and its descendants cleanly on the current OS.
pub fn terminate_child_tree(child: &mut std::process::Child, graceful_ms: u64) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            unsafe {
                libc::kill(-pid, libc::SIGTERM);
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(graceful_ms);
        // Keep the group leader unreaped until the entire grace period has passed.
        // Descendants can remain alive even after the direct child exits.
        while std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if pid > 0 {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(windows)]
    {
        let _ = graceful_ms;
        let pid = child.id();
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = graceful_ms;
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn termination_kills_descendant_after_parent_exits() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "qtr-tree-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script =
            "trap 'exit 0' TERM; (trap '' TERM; sleep 1; touch escaped) & echo ready; wait";
        let mut child = Command::new("sh")
            .args(["-c", script])
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        assert_eq!(line.trim(), "ready");
        super::terminate_child_tree(&mut child, 100);
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!dir.join("escaped").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    use super::*;

    #[test]
    fn quotes_paths_safely_for_macos_and_windows() {
        assert_eq!(
            posix_single_quote("/tmp/a b/c'd.log"),
            "'/tmp/a b/c'\\''d.log'"
        );
        assert_eq!(
            applescript_escape(r#"tail -f "a\b""#),
            r#"tail -f \"a\\b\""#
        );
        assert_eq!(
            powershell_single_quote(r"C:\Users\o'brien\a.log"),
            r"'C:\Users\o''brien\a.log'"
        );
    }

    #[test]
    fn state_and_config_dirs_are_non_empty() {
        assert!(!state_base_dir().as_os_str().is_empty());
        let _ = config_base_dir();
    }
}
