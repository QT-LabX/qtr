//! Owner-confirmed, argv-only host package helper (`qtr pkg`).
//!
//! AI sub-agents stay inside `--sandbox` (no outbound package registry access).
//! When a project needs `npm install`, `cargo add`, `flutter pub get`, etc.,
//! the owner runs `qtr pkg <manager> <args...>` (dry-run preview by default,
//! `--execute` runs directly with argv-only execution and records to `audit.jsonl`).

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::Command;

use crate::audit;
use crate::error::{RunnerError, StopKind};
use crate::ui::{Tone, Ui};

const ALLOWED_MANAGERS: &[&str] = &[
    "npm", "pnpm", "yarn", "cargo", "pip", "pip3", "flutter", "dart",
];

/// Validates manager allowlist and rejects shell metacharacters / NUL bytes in args.
pub fn validate_pkg_command(manager: &str, pkg_args: &[String]) -> Result<(), RunnerError> {
    if !ALLOWED_MANAGERS.contains(&manager) {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "unsupported package manager '{manager}' (allowed: {})",
                ALLOWED_MANAGERS.join(", ")
            ),
        ));
    }
    if pkg_args.is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("missing arguments for `qtr pkg {manager} <args...>`"),
        ));
    }
    for a in pkg_args {
        if a.is_empty() || a.contains('\0') {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "package argument cannot be empty or contain NUL bytes",
            ));
        }
        if a.chars()
            .any(|c| matches!(c, ';' | '|' | '&' | '`' | '$' | '\n' | '\r'))
        {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!("blocked shell metacharacter in package argument: '{a}'"),
            ));
        }
    }
    Ok(())
}

pub fn run_pkg_command(
    worktree: &Path,
    state_dir: &Path,
    sub_args: &[String],
    execute: bool,
    ui: Ui,
) -> Result<(), RunnerError> {
    let Some(manager) = sub_args.first().map(String::as_str) else {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "usage: qtr pkg <{}> <args...> [--execute]",
                ALLOWED_MANAGERS.join("|")
            ),
        ));
    };
    let pkg_args: Vec<String> = sub_args[1..]
        .iter()
        .filter(|a| a.as_str() != "--execute")
        .cloned()
        .collect();
    validate_pkg_command(manager, &pkg_args)?;

    let display = format!("{manager} {}", pkg_args.join(" "));
    if !execute {
        ui.notice_card(
            "HOST PACKAGE HELPER · DRY RUN",
            &[
                format!("Command:   {display}"),
                format!("Directory: {}", worktree.display()),
                "Mode:      argv-only (zero shell interpolation); pass `--execute` to run."
                    .to_string(),
            ],
            Tone::Info,
        );
        return Ok(());
    }

    if io::stdin().is_terminal() {
        ui.notice_card(
            "CONFIRM HOST PACKAGE COMMAND",
            &[
                format!("Command:   {display}"),
                format!("Directory: {}", worktree.display()),
                "Network:   runs on host outside AI sandbox with your explicit approval."
                    .to_string(),
            ],
            Tone::Warn,
        );
        print!("  Run `{display}` on host? [y/N]: ");
        let _ = io::stdout().flush();
        let mut ans = String::new();
        io::stdin()
            .read_line(&mut ans)
            .map_err(|e| RunnerError::new(StopKind::IoError, format!("read confirmation: {e}")))?;
        if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            ui.step_rust("PKG", "cancelled by owner", true);
            return Ok(());
        }
    }

    let _ = audit::append_event(state_dir, "pkg_exec", "owner", &display);
    let status = Command::new(manager)
        .args(&pkg_args)
        .current_dir(worktree)
        .status()
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("spawn `{manager}`: {e}")))?;

    if !status.success() {
        return Err(RunnerError::new(
            StopKind::CheckFailed,
            format!("`{display}` exited with status {:?}", status.code()),
        ));
    }
    ui.step_rust("PKG", &format!("finished `{display}` (exit 0)"), true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowlist_and_blocks_shell_metacharacters() {
        assert!(validate_pkg_command("npm", &["install".into(), "zod".into()]).is_ok());
        assert!(validate_pkg_command("cargo", &["add".into(), "serde".into()]).is_ok());
        assert!(validate_pkg_command("rm", &["-rf".into(), "/".into()]).is_err());
        assert!(validate_pkg_command("npm", &[]).is_err());
        assert!(validate_pkg_command("npm", &["install".into(), "foo;whoami".into()]).is_err());
        assert!(validate_pkg_command("pip", &["install".into(), "$(id)".into()]).is_err());
    }
}
