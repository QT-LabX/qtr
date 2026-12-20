//! Git worktree isolation per milestone (`qtr worktree`, F-16).
//!
//! Creates isolated sibling worktrees on branch `qtr/<milestone-id>` so milestones can be
//! built, tested, and rolled back safely without disturbing the owner's main checkout.
//! Dry-run by default: `--execute` is required to create or remove worktrees.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::audit;
use crate::error::{RunnerError, StopKind};
use crate::ui::{Tone, Ui};

pub const WORKTREE_SUBDIR: &str = ".qtr-worktrees";

/// Validates a milestone slug for safe use as a directory name and Git branch suffix.
pub fn validate_milestone_slug(raw: &str) -> Result<String, RunnerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            "milestone id must be 1..=64 characters",
        ));
    }
    if trimmed.contains("..") || trimmed.starts_with('-') || trimmed.starts_with('.') {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("unsafe milestone id '{trimmed}'"),
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("milestone id '{trimmed}' may only contain ASCII letters, digits, '-', '_'"),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn branch_name_for(slug: &str) -> String {
    format!("qtr/{slug}")
}

pub fn worktree_path_for(repo_root: &Path, slug: &str) -> PathBuf {
    repo_root.join(WORKTREE_SUBDIR).join(slug)
}

fn run_git_os(cwd: &Path, args: &[&OsStr]) -> Result<String, RunnerError> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("failed to run git: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let joined = args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("git {joined} failed: {}", stderr.trim()),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn is_subdir_gitignored(repo_root: &Path, rel: &str) -> bool {
    Command::new("git")
        .args(["check-ignore", "-q", rel])
        .current_dir(repo_root)
        .status()
        .is_ok_and(|s| s.success())
}

/// CLI handler for `qtr worktree [list|create <id>|remove <id>] [--execute]`.
pub fn run_worktree_command(
    repo_root: &Path,
    state_dir: &Path,
    action: Option<&str>,
    milestone: Option<&str>,
    execute: bool,
    ui: Ui,
) -> Result<(), RunnerError> {
    match action.unwrap_or("list").to_ascii_lowercase().as_str() {
        "list" => {
            let out = run_git_os(repo_root, &[OsStr::new("worktree"), OsStr::new("list")])?;
            let lines: Vec<String> = out.lines().map(str::to_string).collect();
            ui.notice_card("GIT WORKTREES", &lines, Tone::Info);
            Ok(())
        }
        "create" => {
            let raw_id = milestone.ok_or_else(|| {
                RunnerError::new(
                    StopKind::ConfigError,
                    "usage: qtr worktree create <milestone-id> [--execute]",
                )
            })?;
            let slug = validate_milestone_slug(raw_id)?;
            let branch = branch_name_for(&slug);
            let target = worktree_path_for(repo_root, &slug);
            let ignored = is_subdir_gitignored(repo_root, WORKTREE_SUBDIR);

            if !execute {
                let mut lines = vec![
                    format!("Branch:   {branch}"),
                    format!("Path:     {}", target.display()),
                    format!(
                        "Command:  git worktree add -b {branch} {}",
                        target.display()
                    ),
                    "Pass --execute to create this isolated worktree.".to_string(),
                ];
                if !ignored {
                    lines.push(format!(
                        "Note:     add `{WORKTREE_SUBDIR}/` to .gitignore so main-repo preflight stays clean."
                    ));
                }
                ui.notice_card("WORKTREE CREATE · DRY RUN", &lines, Tone::Warn);
                return Ok(());
            }

            let created_parent = target.parent().is_some_and(|p| !p.exists());
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    RunnerError::new(StopKind::IoError, format!("create worktree dir: {e}"))
                })?;
            }
            if let Err(err) = run_git_os(
                repo_root,
                &[
                    OsStr::new("worktree"),
                    OsStr::new("add"),
                    OsStr::new("-b"),
                    OsStr::new(&branch),
                    target.as_os_str(),
                ],
            ) {
                if created_parent && let Some(parent) = target.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
                return Err(err);
            }
            let target_str = target.display().to_string();
            let _ = audit::append_event(
                state_dir,
                "worktree_created",
                "qtr",
                &format!("branch={branch} path={target_str}"),
            );
            let mut lines = vec![
                format!("Branch:  {branch}"),
                format!("Path:    {target_str}"),
                format!("Next:    qtr --worktree {target_str}"),
            ];
            if !ignored {
                lines.push(format!(
                    "Note:    add `{WORKTREE_SUBDIR}/` to .gitignore so main-repo preflight stays clean."
                ));
            }
            ui.notice_card("WORKTREE CREATED", &lines, Tone::Ok);
            Ok(())
        }
        "remove" => {
            let raw_id = milestone.ok_or_else(|| {
                RunnerError::new(
                    StopKind::ConfigError,
                    "usage: qtr worktree remove <milestone-id> [--execute]",
                )
            })?;
            let slug = validate_milestone_slug(raw_id)?;
            let target = worktree_path_for(repo_root, &slug);
            let target_str = target.display().to_string();

            if !execute {
                ui.notice_card(
                    "WORKTREE REMOVE · DRY RUN",
                    &[
                        format!("Path:     {target_str}"),
                        format!("Command:  git worktree remove {target_str}"),
                        "Pass --execute to remove this clean worktree.".to_string(),
                    ],
                    Tone::Warn,
                );
                return Ok(());
            }

            run_git_os(
                repo_root,
                &[
                    OsStr::new("worktree"),
                    OsStr::new("remove"),
                    target.as_os_str(),
                ],
            )?;
            let _ = audit::append_event(
                state_dir,
                "worktree_removed",
                "qtr",
                &format!("path={target_str}"),
            );
            ui.notice_card(
                "WORKTREE REMOVED",
                &[format!("Removed {target_str}")],
                Tone::Ok,
            );
            Ok(())
        }
        other => Err(RunnerError::new(
            StopKind::ConfigError,
            format!("unknown worktree subcommand '{other}' (use: list | create | remove)"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_milestone_slugs_strictly() {
        assert_eq!(
            validate_milestone_slug("M01_auth-fix").unwrap(),
            "M01_auth-fix"
        );
        assert!(validate_milestone_slug("../escape").is_err());
        assert!(validate_milestone_slug("a/b").is_err());
        assert!(validate_milestone_slug("-flag").is_err());
        assert!(validate_milestone_slug("").is_err());
        assert_eq!(branch_name_for("M01"), "qtr/M01");
    }
}
