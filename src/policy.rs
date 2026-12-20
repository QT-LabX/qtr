//! Policy-as-code enforcement (`qtr.policy.toml`, F-02).
//!
//! Enforced deterministically by Rust — never by trusting LLM prompts alone.
//! All fields use `#[serde(deny_unknown_fields)]` so typos fail closed.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{RunnerError, StopKind};
use crate::git::path_is_allowed;
use crate::ui::{Tone, Ui};

pub const POLICY_FILE_NAME: &str = "qtr.policy.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    /// If non-empty, every modified file must match at least one prefix/path.
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    /// Files or directory prefixes that may never be modified (e.g. `.github/workflows/`, `secrets/`).
    #[serde(default)]
    pub forbidden_paths: Vec<String>,
    /// Executable names or command substrings blocked from running as check commands.
    #[serde(default)]
    pub forbidden_commands: Vec<String>,
    /// Maximum total changed lines (insertions + deletions) permitted per milestone.
    #[serde(default)]
    pub max_diff_lines: Option<usize>,
    /// If non-empty, only these model IDs may be invoked.
    #[serde(default)]
    pub allowed_models: Vec<String>,
    /// Whether `--commit-accepted` local commits are permitted by repo policy.
    #[serde(default = "default_true")]
    pub allow_local_commit: bool,
    /// Require at least one owner-approved check command before accepting changes.
    #[serde(default)]
    pub require_checks: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyViolation {
    pub rule: &'static str,
    pub message: String,
}

pub fn policy_path(worktree: &Path) -> PathBuf {
    worktree.join(POLICY_FILE_NAME)
}

/// Loads `<worktree>/qtr.policy.toml` if present. Returns `Ok(None)` if absent; fails closed on invalid TOML.
pub fn load_policy(worktree: &Path) -> Result<Option<PolicyConfig>, RunnerError> {
    let path = policy_path(worktree);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).map_err(|e| {
        RunnerError::new(
            StopKind::ConfigError,
            format!("failed to read policy {}: {e}", path.display()),
        )
    })?;
    let cfg: PolicyConfig = toml::from_str(&raw).map_err(|e| {
        RunnerError::new(
            StopKind::ConfigError,
            format!("invalid policy file {}: {e}", path.display()),
        )
    })?;
    Ok(Some(cfg))
}

impl PolicyConfig {
    pub fn starter_toml() -> &'static str {
        r#"# QTR Policy-as-Code (enforced by Rust, never only by prompts)
# Remove comments and adjust rules for your repository.

allowed_paths = []
forbidden_paths = [".env", ".github/workflows/", "secrets/"]
forbidden_commands = ["rm -rf", "curl | sh", "git push"]
max_diff_lines = 800
allowed_models = []
allow_local_commit = true
require_checks = true
"#
    }

    /// Evaluates changed paths and optional total diff line count against policy rules.
    pub fn check_changes(
        &self,
        changed_paths: &[String],
        total_diff_lines: Option<usize>,
    ) -> Vec<PolicyViolation> {
        let mut violations = Vec::new();
        for changed in changed_paths {
            if !self.forbidden_paths.is_empty() && path_is_forbidden(changed, &self.forbidden_paths)
            {
                violations.push(PolicyViolation {
                    rule: "forbidden_paths",
                    message: format!("path '{changed}' is blocked by qtr.policy.toml"),
                });
            }
            if !self.allowed_paths.is_empty() && !path_is_allowed(changed, &self.allowed_paths) {
                violations.push(PolicyViolation {
                    rule: "allowed_paths",
                    message: format!("path '{changed}' is outside policy allowed_paths"),
                });
            }
        }
        if let (Some(limit), Some(actual)) = (self.max_diff_lines, total_diff_lines)
            && actual > limit
        {
            violations.push(PolicyViolation {
                rule: "max_diff_lines",
                message: format!("diff size ({actual} lines) exceeds policy cap ({limit} lines)"),
            });
        }
        violations
    }

    /// Checks whether a proposed check command violates `forbidden_commands`.
    pub fn check_command(&self, program: &str, args: &[String]) -> Option<PolicyViolation> {
        let full = if args.is_empty() {
            program.to_string()
        } else {
            format!("{program} {}", args.join(" "))
        };
        let lower = full.to_ascii_lowercase();
        for banned in &self.forbidden_commands {
            let b = banned.trim().to_ascii_lowercase();
            if !b.is_empty() && lower.contains(&b) {
                return Some(PolicyViolation {
                    rule: "forbidden_commands",
                    message: format!("command '{full}' matches blocked rule '{banned}'"),
                });
            }
        }
        None
    }

    /// Checks whether a model ID is permitted by `allowed_models` (empty list = allow all).
    pub fn check_model(&self, model: &str) -> Option<PolicyViolation> {
        if self.allowed_models.is_empty() {
            return None;
        }
        if self
            .allowed_models
            .iter()
            .any(|m| m.eq_ignore_ascii_case(model.trim()))
        {
            return None;
        }
        Some(PolicyViolation {
            rule: "allowed_models",
            message: format!(
                "model '{model}' is not in policy allowed_models ({})",
                self.allowed_models.join(", ")
            ),
        })
    }

    pub fn check_commit_allowed(&self, requested_commit: bool) -> Option<PolicyViolation> {
        if requested_commit && !self.allow_local_commit {
            return Some(PolicyViolation {
                rule: "allow_local_commit",
                message: "local auto-commit is disabled by qtr.policy.toml".to_string(),
            });
        }
        None
    }
}

/// Matches root/prefix forbidden rules via `path_is_allowed`, AND matches basename-only rules
/// (no `/`, e.g. `.env`) against any nested directory/file component (plus `.env.*` variants).
fn path_is_forbidden(changed: &str, rules: &[String]) -> bool {
    if path_is_allowed(changed, rules) {
        return true;
    }
    let normalized = changed.replace('\\', "/");
    for rule in rules {
        let r = rule.trim().trim_end_matches('/');
        if r.is_empty() || r.contains('/') {
            continue;
        }
        for comp in normalized.split('/') {
            if comp == r || (r == ".env" && comp.starts_with(".env.")) {
                return true;
            }
        }
    }
    false
}

/// CLI handler for `qtr policy [check|init]`.
pub fn run_policy_command(
    worktree: &Path,
    action: Option<&str>,
    ui: Ui,
) -> Result<(), RunnerError> {
    match action.unwrap_or("check").to_ascii_lowercase().as_str() {
        "init" => {
            let path = policy_path(worktree);
            if path.exists() {
                ui.notice_card(
                    "POLICY ALREADY EXISTS",
                    &[format!("Found {}", path.display())],
                    Tone::Warn,
                );
                return Ok(());
            }
            fs::write(&path, PolicyConfig::starter_toml()).map_err(|e| {
                RunnerError::new(
                    StopKind::IoError,
                    format!("write policy {}: {e}", path.display()),
                )
            })?;
            ui.notice_card(
                "POLICY CREATED",
                &[
                    format!("Saved {}", path.display()),
                    "Edit rules to match your team's security & scope boundaries.".to_string(),
                ],
                Tone::Ok,
            );
            Ok(())
        }
        "check" => match load_policy(worktree)? {
            None => {
                ui.notice_card(
                    "POLICY CHECK",
                    &[
                        format!("No {POLICY_FILE_NAME} found in {}", worktree.display()),
                        "Run `qtr policy init` to generate a starter policy file.".to_string(),
                    ],
                    Tone::Info,
                );
                Ok(())
            }
            Some(policy) => {
                let changed = crate::git::changed_paths(worktree).unwrap_or_default();
                let diff_lines = crate::git::diff_line_count(worktree);
                let violations = policy.check_changes(&changed, diff_lines);
                if violations.is_empty() {
                    ui.notice_card(
                        "POLICY CHECK · PASS",
                        &[
                            format!("Policy file:     {}", policy_path(worktree).display()),
                            format!("Changed paths:   {}", changed.len()),
                            format!(
                                "Diff lines:      {}",
                                diff_lines
                                    .map(|n| n.to_string())
                                    .unwrap_or_else(|| "unknown".to_string())
                            ),
                            format!("Forbidden rules: {}", policy.forbidden_paths.len()),
                            format!(
                                "Max diff lines:  {}",
                                policy
                                    .max_diff_lines
                                    .map(|n| n.to_string())
                                    .unwrap_or_else(|| "unlimited".to_string())
                            ),
                        ],
                        Tone::Ok,
                    );
                    Ok(())
                } else {
                    let lines: Vec<String> = violations
                        .iter()
                        .map(|v| format!("[{}] {}", v.rule, v.message))
                        .collect();
                    ui.notice_card("POLICY CHECK · VIOLATION", &lines, Tone::Err);
                    Err(RunnerError::new(
                        StopKind::OutOfScopeChange,
                        format!("{} policy violation(s) detected", violations.len()),
                    ))
                }
            }
        },
        other => Err(RunnerError::new(
            StopKind::ConfigError,
            format!("unknown policy subcommand '{other}' (use: check | init)"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_forbidden_allowed_diff_command_and_model_rules() {
        let policy: PolicyConfig = toml::from_str(
            r#"
allowed_paths = ["src/", "docs/"]
forbidden_paths = ["src/secrets/", ".env"]
forbidden_commands = ["rm -rf", "git push"]
max_diff_lines = 100
allowed_models = ["gpt-5.4", "gemini-helium"]
allow_local_commit = false
require_checks = true
"#,
        )
        .unwrap();

        let v = policy.check_changes(
            &[
                "src/lib.rs".to_string(),
                "src/secrets/key.txt".to_string(),
                "apps/api/.env".to_string(),
                "packages/web/.env.local".to_string(),
                "Cargo.toml".to_string(),
            ],
            Some(150),
        );
        let rules: Vec<&str> = v.iter().map(|x| x.rule).collect();
        assert_eq!(
            rules.iter().filter(|&&r| r == "forbidden_paths").count(),
            3,
            "nested .env and .env.local must be blocked: {v:?}"
        );
        assert!(rules.contains(&"allowed_paths"));
        assert!(rules.contains(&"max_diff_lines"));

        assert!(
            policy
                .check_command("git", &["push".to_string(), "origin".to_string()])
                .is_some()
        );
        assert!(
            policy
                .check_command("cargo", &["test".to_string()])
                .is_none()
        );
        assert!(policy.check_model("gpt-5.4").is_none());
        assert!(policy.check_model("unknown-model").is_some());
        assert!(policy.check_commit_allowed(true).is_some());
    }

    #[test]
    fn starter_policy_parses_strictly() {
        let parsed: PolicyConfig = toml::from_str(PolicyConfig::starter_toml()).unwrap();
        assert!(parsed.require_checks);
        assert!(parsed.allow_local_commit);
    }
}
