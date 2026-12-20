use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{RunnerError, StopKind};
use crate::sanitize::sanitize_and_truncate;

#[derive(Debug, Clone)]
pub struct GitSnapshot {
    pub branch: String,
    pub head_commit: String,
}

#[derive(Debug, Clone)]
pub struct GitChangeReport {
    pub changed_paths: Vec<String>,
    pub diff_stat: String,
}

pub fn detect_repo_root(start: &Path) -> Result<PathBuf, RunnerError> {
    let out = run_git(start, &["rev-parse", "--show-toplevel"])?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("not inside a Git repository: {}", start.display()),
        ));
    }
    Ok(PathBuf::from(trimmed))
}

pub fn current_branch(worktree: &Path) -> Result<String, RunnerError> {
    let branch = run_git(worktree, &["branch", "--show-current"])?
        .trim()
        .to_string();
    if branch.is_empty() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            "worktree is on a detached HEAD; expected a named branch",
        ));
    }
    Ok(branch)
}

/// Stages ONLY the verified changed paths and creates a single local commit.
/// Never pushes, never resets, and never modifies unrelated files.
pub fn commit_accepted_changes(
    worktree: &Path,
    milestone_id: &str,
    milestone_title: &str,
    changed_paths: &[String],
) -> Result<String, RunnerError> {
    if changed_paths.is_empty() {
        return run_git(worktree, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string());
    }
    let mut add_args: Vec<&str> = vec!["add", "--"];
    for p in changed_paths {
        add_args.push(p.as_str());
    }
    run_git(worktree, &add_args)?;

    let clean_title: String = milestone_title
        .chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .take(72)
        .collect();
    let msg = format!("qtr({milestone_id}): {clean_title}");
    run_git(worktree, &["commit", "-m", &msg])?;
    let sha = run_git(worktree, &["rev-parse", "HEAD"])?;
    Ok(sha.trim().to_string())
}

pub fn verify_preflight(
    worktree: &Path,
    expected_branch: &str,
) -> Result<GitSnapshot, RunnerError> {
    if !worktree.is_dir() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("worktree directory does not exist: {}", worktree.display()),
        ));
    }

    let is_inside = run_git(worktree, &["rev-parse", "--is-inside-work-tree"])?;
    if is_inside.trim() != "true" {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("path is not a Git worktree: {}", worktree.display()),
        ));
    }

    let branch = run_git(worktree, &["branch", "--show-current"])?
        .trim()
        .to_string();
    if branch.is_empty() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            "worktree is on a detached HEAD; expected a named branch",
        ));
    }
    if branch != expected_branch {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("branch mismatch: expected '{expected_branch}', found '{branch}'"),
        ));
    }

    let head_commit = run_git(worktree, &["rev-parse", "HEAD"])?
        .trim()
        .to_string();
    if head_commit.is_empty() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            "could not read HEAD commit",
        ));
    }

    let status_out = run_git_bytes(worktree, &["status", "--porcelain=v1", "-z", "-uall"])?;
    let changed = parse_porcelain_z(&status_out);
    if !changed.is_empty() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!(
                "worktree is not clean ({} modified/untracked path(s), e.g. {}); stop rather than overwrite",
                changed.len(),
                changed[0]
            ),
        ));
    }

    Ok(GitSnapshot {
        branch,
        head_commit,
    })
}

pub fn changed_paths(worktree: &Path) -> Result<Vec<String>, RunnerError> {
    let status_out = run_git_bytes(worktree, &["status", "--porcelain=v1", "-z", "-uall"])?;
    Ok(parse_porcelain_z(&status_out))
}

/// Captures a bounded, secret-redacted, read-only Git snapshot directly via Rust (outside AI
/// sandboxes) so Lead & sub-agents have verified Git state even on linked Git worktrees whose
/// `.git` pointer resides outside the sandboxed directory.
pub fn coordinator_git_snapshot(worktree: &Path) -> String {
    if detect_repo_root(worktree).is_err() {
        return format!(
            "Coordinator-Verified Workspace Status: `{}` is NOT a Git repository yet (greenfield/non-Git workspace). Planning, scaffolding, implementation, builds, and tests are all supported; run `git init` whenever you want Git tracking.",
            worktree.display()
        );
    }
    let sections: &[(&str, &[&str])] = &[
        ("status -sb", &["status", "-sb"]),
        ("branch -vv", &["branch", "-vv"]),
        ("log -n 10", &["log", "-n", "10", "--oneline", "--decorate"]),
        ("remote -v", &["remote", "-v"]),
        ("diff --stat", &["diff", "--stat"]),
        ("worktree list", &["worktree", "list"]),
    ];

    let mut out = String::from(
        "Coordinator-Verified Git Snapshot (read-only, executed directly by QTR outside AI sandbox — cite as verified facts; never report `.git` permission denied):",
    );
    for (label, args) in sections {
        let content = match run_git(worktree, args) {
            Ok(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    "(clean / empty)".to_string()
                } else {
                    crate::sanitize::redact_secrets(&sanitize_and_truncate(trimmed, 700))
                }
            }
            Err(e) => format!("(unavailable: {})", sanitize_and_truncate(&e.message, 160)),
        };
        out.push_str(&format!("\n[git {label}]\n{content}"));
    }
    out
}

/// Returns total changed lines (insertions + deletions) across tracked changes vs `HEAD`.
/// Binary files (`-`) are skipped; returns `None` if `git diff --numstat` fails.
pub fn diff_line_count(worktree: &Path) -> Option<usize> {
    let out = run_git(worktree, &["diff", "--numstat", "HEAD"]).ok()?;
    let mut total = 0usize;
    for line in out.lines() {
        let mut cols = line.split_whitespace();
        let added = cols.next()?.parse::<usize>().ok();
        let deleted = cols.next()?.parse::<usize>().ok();
        if let (Some(a), Some(d)) = (added, deleted) {
            total = total.saturating_add(a).saturating_add(d);
        }
    }
    Some(total)
}

/// Records the index entries and the raw contents of changed files.
pub fn candidate_identity(worktree: &Path, head: &str) -> Result<String, RunnerError> {
    let report = collect_changes(worktree, head, 0)?;
    let index = run_git_bytes(worktree, &["ls-files", "--stage", "-z"])?;
    let mut records = vec![crate::audit::sha256_hex(&index)];
    for path in report.changed_paths {
        let source = worktree.join(&path);
        let content = match std::fs::symlink_metadata(&source) {
            Ok(meta) if meta.is_file() => std::fs::read(&source).map(|bytes| {
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode()
                };
                #[cfg(not(unix))]
                let mode = 0;
                format!("file:{mode}:{}", crate::audit::sha256_hex(&bytes))
            }),
            Ok(meta) if meta.is_symlink() => std::fs::read_link(&source).map(|target| {
                format!(
                    "link:{}",
                    crate::audit::sha256_hex(target.as_os_str().as_encoded_bytes())
                )
            }),
            Ok(_) => {
                return Err(RunnerError::new(
                    StopKind::OutOfScopeChange,
                    format!("unsupported changed file type: {path}"),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("missing".into()),
            Err(error) => Err(error),
        }
        .map_err(|error| {
            RunnerError::new(
                StopKind::IoError,
                format!("read candidate path {path}: {error}"),
            )
        })?;
        records.push(format!("{}:{path}:{content}", path.len()));
    }
    Ok(crate::audit::sha256_hex(records.join("\n").as_bytes()))
}

pub fn collect_changes(
    worktree: &Path,
    starting_head: &str,
    max_diff_stat_bytes: usize,
) -> Result<GitChangeReport, RunnerError> {
    let head_commit = run_git(worktree, &["rev-parse", "HEAD"])?
        .trim()
        .to_string();
    if head_commit != starting_head {
        return Err(RunnerError::new(
            StopKind::OutOfScopeChange,
            format!(
                "HEAD changed unexpectedly from '{starting_head}' to '{head_commit}' (local commits are disabled)"
            ),
        ));
    }

    let status_out = run_git_bytes(worktree, &["status", "--porcelain=v1", "-z", "-uall"])?;
    let changed_paths = parse_porcelain_z(&status_out);

    let tracked_stat = run_git(worktree, &["diff", "--stat", "HEAD"])?;
    let diff_stat = if tracked_stat.trim().is_empty() && !changed_paths.is_empty() {
        format!(
            "(no tracked diff; {} untracked/status path(s): {})",
            changed_paths.len(),
            changed_paths.join(", ")
        )
    } else {
        sanitize_and_truncate(tracked_stat.trim(), max_diff_stat_bytes)
    };

    Ok(GitChangeReport {
        changed_paths,
        diff_stat,
    })
}

pub fn enforce_allowed_paths(
    changed_paths: &[String],
    allowed_paths: &[String],
) -> Result<(), RunnerError> {
    let mut violations = Vec::new();
    for changed in changed_paths {
        if !path_is_allowed(changed, allowed_paths) {
            violations.push(changed.clone());
        }
    }
    if !violations.is_empty() {
        return Err(RunnerError::new(
            StopKind::OutOfScopeChange,
            format!(
                "unexpected changes outside approved allowed_paths: {}",
                violations.join(", ")
            ),
        ));
    }
    Ok(())
}

pub fn path_is_allowed(changed: &str, allowed_paths: &[String]) -> bool {
    let c_path = Path::new(changed);
    for comp in c_path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return false;
        }
    }
    let normalized_changed = normalize_rel(c_path);
    for allowed in allowed_paths {
        let trimmed = allowed.trim_end_matches('/');
        let normalized_allowed = normalize_rel(Path::new(trimmed));
        if normalized_allowed.is_empty() {
            continue;
        }
        if normalized_changed == normalized_allowed {
            return true;
        }
        let prefix = format!("{normalized_allowed}/");
        if normalized_changed.starts_with(&prefix) {
            return true;
        }
    }
    false
}

fn normalize_rel(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn parse_porcelain_z(bytes: &[u8]) -> Vec<String> {
    let mut paths = BTreeSet::new();
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        let path_part = String::from_utf8_lossy(&entry[3..]).to_string();
        if !path_part.is_empty() {
            paths.insert(path_part);
        }
        // Renames/copies emit the original path as the next NUL-separated token.
        if (matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C'))
            && let Some(orig) = parts.next()
            && !orig.is_empty()
        {
            paths.insert(String::from_utf8_lossy(orig).to_string());
        }
    }
    paths.into_iter().collect()
}

fn run_git(worktree: &Path, args: &[&str]) -> Result<String, RunnerError> {
    let bytes = run_git_bytes(worktree, args)?;
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

pub fn diff_stat_since(worktree: &Path, target_ref: &str) -> Result<String, RunnerError> {
    run_git(worktree, &["diff", "--stat", target_ref])
}

pub fn log_oneline_since(
    worktree: &Path,
    target_ref: Option<&str>,
    max_count: usize,
) -> Result<Vec<String>, RunnerError> {
    let max_flag = format!("-n{max_count}");
    let range = target_ref.map(|r| format!("{r}..HEAD"));
    let mut args: Vec<&str> = vec!["log", "--oneline", &max_flag];
    if let Some(ref rng) = range {
        args.push(rng.as_str());
    }
    let out = run_git(worktree, &args)?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect())
}

#[derive(Debug, Clone)]
pub struct RollbackPlan {
    pub target_ref: String,
    pub commits_to_revert: Vec<String>,
    pub tracked_dirty: Vec<String>,
    pub untracked_preserved: Vec<String>,
    pub backup_branch: Option<String>,
    pub executed: bool,
}

/// Computes (and optionally executes) a safe non-destructive rollback.
/// - Never deletes untracked files.
/// - Creates a `qtr-backup/<epoch>` branch ref at current `HEAD` before reverting.
/// - Reverts commits newer than `target_ref` using `git revert --no-edit`.
pub fn rollback_safe(
    worktree: &Path,
    target_ref: &str,
    execute: bool,
) -> Result<RollbackPlan, RunnerError> {
    let _target_sha = run_git(worktree, &["rev-parse", "--verify", target_ref])?;
    let head_sha = run_git(worktree, &["rev-parse", "HEAD"])?
        .trim()
        .to_string();

    let status_out = run_git_bytes(worktree, &["status", "--porcelain=v1", "-z", "-uall"])?;
    let mut tracked_dirty = Vec::new();
    let mut untracked_preserved = Vec::new();
    for entry in status_out.split(|&b| b == 0) {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[0..2];
        let path = String::from_utf8_lossy(&entry[3..]).to_string();
        if code == b"??" {
            untracked_preserved.push(path);
        } else {
            tracked_dirty.push(path);
        }
    }

    let range = format!("{target_ref}..HEAD");
    let commits_raw = run_git(worktree, &["rev-list", "--first-parent", &range])?;
    let commits_to_revert: Vec<String> = commits_raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();

    if !execute {
        return Ok(RollbackPlan {
            target_ref: target_ref.to_string(),
            commits_to_revert,
            tracked_dirty,
            untracked_preserved,
            backup_branch: None,
            executed: false,
        });
    }

    let backup_branch = if !commits_to_revert.is_empty() || !tracked_dirty.is_empty() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let bname = format!("qtr-backup/{ts}");
        run_git(worktree, &["branch", &bname, &head_sha])?;
        Some(bname)
    } else {
        None
    };

    if !tracked_dirty.is_empty() {
        run_git(worktree, &["restore", "--staged", "--worktree", "."])?;
    }

    for sha in &commits_to_revert {
        run_git(worktree, &["revert", "--no-edit", sha])?;
    }

    Ok(RollbackPlan {
        target_ref: target_ref.to_string(),
        commits_to_revert,
        tracked_dirty,
        untracked_preserved,
        backup_branch,
        executed: true,
    })
}

fn run_git_bytes(worktree: &Path, args: &[&str]) -> Result<Vec<u8>, RunnerError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(worktree)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            RunnerError::new(
                StopKind::PreflightFailed,
                format!("failed to execute git {}: {e}", args.join(" ")),
            )
        })?;
    if !output.status.success() {
        let stderr = sanitize_and_truncate(&String::from_utf8_lossy(&output.stderr), 300);
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("git {} failed: {}", args.join(" "), stderr.trim()),
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_identity_detects_worktree_and_index_changes() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-candidate-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "QTR Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "QTR Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        git(&["init", "-q"]);
        std::fs::write(dir.join("file"), "original").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", "initial"]);
        let head = run_git(&dir, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(dir.join("file"), "first").unwrap();
        let before = candidate_identity(&dir, head.trim()).unwrap();
        std::fs::write(dir.join("file"), "second").unwrap();
        let after = candidate_identity(&dir, head.trim()).unwrap();
        assert_ne!(before, after);
        git(&["add", "file"]);
        assert_ne!(after, candidate_identity(&dir, head.trim()).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn allowed_path_matching_is_strict() {
        let allowed = vec!["src/".to_string(), "README.md".to_string()];
        assert!(path_is_allowed("src/lib.rs", &allowed));
        assert!(path_is_allowed("src/nested/mod.rs", &allowed));
        assert!(path_is_allowed("README.md", &allowed));
        assert!(!path_is_allowed("src2/lib.rs", &allowed));
        assert!(!path_is_allowed("../etc/passwd", &allowed));
        assert!(!path_is_allowed("/etc/passwd", &allowed));
        assert!(!path_is_allowed("Cargo.toml", &allowed));
    }

    #[test]
    fn parses_porcelain_z_including_renames() {
        let sample = b" M src/lib.rs\0?? notes.txt\0R  new.rs\0old.rs\0";
        let paths = parse_porcelain_z(sample);
        assert_eq!(paths, vec!["new.rs", "notes.txt", "old.rs", "src/lib.rs"]);
    }

    #[test]
    fn coordinator_git_snapshot_reports_sections_without_failing() {
        let snap = coordinator_git_snapshot(Path::new("."));
        assert!(snap.contains("Coordinator-Verified Git Snapshot"));
        assert!(snap.contains("[git status -sb]"));
        assert!(snap.contains("[git branch -vv]"));
        assert!(snap.contains("[git log -n 10]"));
        assert!(snap.contains("[git worktree list]"));
    }
}
