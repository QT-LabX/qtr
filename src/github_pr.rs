//! GitHub Pull Request integration (`qtr pr`, F-24).
//!
//! Builds a structured PR title & Markdown body from QTR's `ledger.json`, latest checkpoint,
//! and audit hash-chain status. Dry-run by default: `--execute` invokes `gh pr create` via an
//! argv array (zero shell interpolation; never pushes or runs without explicit `--execute`).

use std::path::Path;
use std::process::Command;

use crate::audit;
use crate::error::{RunnerError, StopKind};
use crate::sanitize::redact_secrets;
use crate::state::{Checkpoint, MilestoneLedger, StateStore, find_latest_checkpoint};
use crate::ui::{Tone, Ui};

#[derive(Debug, Clone)]
pub struct PrDraft {
    pub title: String,
    pub body: String,
    pub head_branch: String,
}

/// Composes a deterministic, secret-free PR draft from local QTR state.
pub fn build_pr_draft(
    branch: &str,
    ledger: &MilestoneLedger,
    latest_cp: Option<&Checkpoint>,
    audit_outcome: &audit::VerifyOutcome,
) -> PrDraft {
    let title = if let Some(last) = ledger.completed.last() {
        format!("qtr({}): {}", last.milestone_id, last.summary)
    } else {
        format!("qtr: changes from {branch}")
    };
    let clean_title: String = title
        .chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .take(96)
        .collect();

    let mut md = String::new();
    md.push_str("## Summary\n\n");
    md.push_str(&format!("- **Branch:** `{branch}`\n"));
    md.push_str(&format!(
        "- **Completed milestones:** {}\n",
        ledger.completed.len()
    ));
    md.push_str(&format!(
        "- **Audit chain:** {} ({} entries)\n\n",
        if audit_outcome.valid {
            "VERIFIED"
        } else {
            "BROKEN"
        },
        audit_outcome.total_entries
    ));

    if !ledger.completed.is_empty() {
        md.push_str("## Milestones\n\n");
        md.push_str("| Milestone | Checks | Summary |\n| :--- | :--- | :--- |\n");
        for m in &ledger.completed {
            md.push_str(&format!(
                "| `{}` | {}/{} | {} |\n",
                m.milestone_id,
                m.checks_passed,
                m.checks_total,
                m.summary.replace('|', "/")
            ));
        }
        md.push('\n');
    }

    if let Some(cp) = latest_cp
        && !cp.checks.is_empty()
    {
        md.push_str("## Latest Checks\n\n");
        for c in &cp.checks {
            let status = if c.passed { "PASS" } else { "FAIL" };
            md.push_str(&format!(
                "- `{status}` {} (`exit {:?}`)\n",
                c.name, c.exit_code
            ));
        }
        md.push('\n');
    }

    md.push_str(concat!(
        "---\n*Prepared by QTR v",
        env!("CARGO_PKG_VERSION"),
        " (QT LabX Relay)*\n"
    ));

    PrDraft {
        title: redact_secrets(&clean_title),
        body: redact_secrets(&md),
        head_branch: branch.to_string(),
    }
}

/// CLI handler for `qtr pr [comment] [--execute]`.
pub fn run_pr_command(
    worktree: &Path,
    state_dir: &Path,
    branch: &str,
    sub_args: &[String],
    execute: bool,
    ui: Ui,
) -> Result<(), RunnerError> {
    let ledger = StateStore::load_ledger_from(state_dir);
    let latest_cp = find_latest_checkpoint(state_dir).and_then(|p| Checkpoint::load(&p).ok());
    let audit_outcome = audit::verify_chain(state_dir);
    let draft = build_pr_draft(branch, &ledger, latest_cp.as_ref(), &audit_outcome);

    if sub_args.first().map(String::as_str) == Some("comment") {
        // CI-ready Markdown comment output (safe to pipe into `gh pr comment --body-file -`).
        println!("### {}\n\n{}", draft.title, draft.body);
        return Ok(());
    }

    if !execute {
        let mut lines = vec![
            format!("Title:    {}", draft.title),
            format!("Branch:   {}", draft.head_branch),
            format!(
                "Audit:    {} ({} entries)",
                if audit_outcome.valid {
                    "VERIFIED"
                } else {
                    "BROKEN"
                },
                audit_outcome.total_entries
            ),
            format!(
                "Command:  gh pr create --head {} --title \"{}\" --body <draft>",
                draft.head_branch, draft.title
            ),
            "Pass --execute to open this PR via `gh` (requires push & `gh auth login`)."
                .to_string(),
        ];
        if !audit_outcome.valid {
            lines.push(
                "WARNING:  audit chain is broken — --execute will refuse to open this PR."
                    .to_string(),
            );
        }
        lines.push(String::new());
        for l in draft.body.lines().take(12) {
            lines.push(l.to_string());
        }
        ui.notice_card("GITHUB PR · DRY RUN PREVIEW", &lines, Tone::Info);
        return Ok(());
    }

    if !audit_outcome.valid {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!(
                "refusing to open PR: audit chain verification failed ({})",
                audit_outcome.error.unwrap_or_default()
            ),
        ));
    }

    let out = Command::new("gh")
        .args([
            "pr",
            "create",
            "--head",
            &draft.head_branch,
            "--title",
            &draft.title,
            "--body",
            &draft.body,
        ])
        .current_dir(worktree)
        .output()
        .map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("failed to invoke `gh` CLI (is GitHub CLI installed?): {e}"),
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(RunnerError::new(
            StopKind::ModelFailed,
            format!("gh pr create failed: {}", stderr.trim()),
        ));
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let _ = audit::append_event(
        state_dir,
        "pr_created",
        "qtr",
        &format!("branch={branch} url={url}"),
    );
    ui.notice_card(
        "GITHUB PR CREATED",
        &[format!("Title: {}", draft.title), format!("URL:   {url}")],
        Tone::Ok,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_structured_pr_markdown_from_ledger_and_audit() {
        let mut ledger = MilestoneLedger::default();
        ledger.record_completed_detailed(
            "M01",
            "add auth guard",
            Some("abc123".to_string()),
            Some("dual".to_string()),
            1,
            0,
            4,
            4,
        );
        let audit_ok = audit::VerifyOutcome {
            total_entries: 3,
            head_hash: audit::GENESIS_HASH.to_string(),
            valid: true,
            error: None,
        };
        let draft = build_pr_draft("feat/auth", &ledger, None, &audit_ok);
        assert!(draft.title.contains("M01"));
        assert!(draft.body.contains("VERIFIED (3 entries)"));
        assert!(draft.body.contains("4/4"));

        let mut secret_ledger = MilestoneLedger::default();
        secret_ledger.record_completed_detailed(
            "M02",
            "api_key=sk-1234567890abcdef1234567890",
            None,
            None,
            0,
            0,
            1,
            1,
        );
        let redacted = build_pr_draft("feat/sec", &secret_ledger, None, &audit_ok);
        assert!(!redacted.title.contains("sk-1234567890"));
        assert!(!redacted.body.contains("sk-1234567890"));
    }
}
