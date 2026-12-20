use std::fs;
use std::path::Path;

use crate::cli::CliArgs;
use crate::config::Config;
use crate::error::{RunnerError, StopKind};
use crate::git::log_oneline_since;
use crate::plan::resolve_worktree_and_branch;
use crate::state::{Checkpoint, MilestoneLedger, find_latest_checkpoint};
use crate::ui::{Tone, Ui, short_sha};

/// Generates a clean Markdown release/PR summary report from `ledger.json`,
/// the latest checkpoint, and Git commit history (zero model calls).
pub fn run_report(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let (worktree, branch, state_dir) = resolve_worktree_and_branch(args)?;
    let cfg_opt = args
        .config
        .clone()
        .or_else(|| {
            let local = worktree.join("qtr.toml");
            if local.exists() {
                Some(local)
            } else {
                let rm = state_dir.join("roadmap.toml");
                rm.exists().then_some(rm)
            }
        })
        .and_then(|p| Config::load(&p).ok());

    let markdown = build_report_markdown(cfg_opt.as_ref(), &state_dir, &worktree, &branch);
    let out_path = args
        .out_file
        .clone()
        .unwrap_or_else(|| worktree.join("QTR-REPORT.md"));

    fs::write(&out_path, &markdown).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("failed to write report {}: {e}", out_path.display()),
        )
    })?;

    ui.header(
        "REPORT EXPORTED",
        Tone::Ok,
        &[
            ("Repo", worktree.display().to_string()),
            ("Branch", branch),
            ("Output", out_path.display().to_string()),
        ],
    );
    println!();
    for line in markdown.lines().take(28) {
        println!("  {}", ui.muted(line));
    }
    Ok(())
}

pub fn build_report_markdown(
    cfg_opt: Option<&Config>,
    state_dir: &Path,
    worktree: &Path,
    branch: &str,
) -> String {
    let ledger: MilestoneLedger = fs::read_to_string(state_dir.join("ledger.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let latest_cp = find_latest_checkpoint(state_dir).and_then(|p| Checkpoint::load(&p).ok());

    let mut md = String::new();
    md.push_str("# QTR Execution & Release Report\n\n");
    md.push_str(&format!("- **Repository:** `{}`\n", worktree.display()));
    md.push_str(&format!("- **Branch:** `{branch}`\n"));
    if let Some(ref cp) = latest_cp {
        md.push_str(&format!(
            "- **Latest Status:** `{}` (phase: `{}`)\n",
            cp.status, cp.phase
        ));
        if let Some(ref mode) = cp.engine_mode {
            md.push_str(&format!("- **Engine Mode:** `{mode}`\n"));
        }
        md.push_str(&format!("- **Starting HEAD:** `{}`\n", cp.starting_head));
    } else if let Some(cfg) = cfg_opt {
        md.push_str(&format!(
            "- **Engine Mode:** `{}`\n",
            cfg.engine.mode.as_str()
        ));
    }
    md.push('\n');

    md.push_str("## Completed Milestones (Ledger)\n\n");
    if ledger.completed.is_empty() {
        md.push_str("_No completed milestones recorded in `ledger.json` yet._\n\n");
    } else {
        md.push_str("| Milestone | Commit | Engine | Reviews | Fixes | Checks | Summary |\n");
        md.push_str("| :--- | :--- | :--- | :---: | :---: | :---: | :--- |\n");
        for c in &ledger.completed {
            let sha = c
                .commit_sha
                .as_deref()
                .map(short_sha)
                .unwrap_or("uncommitted");
            let engine = c.engine_mode.as_deref().unwrap_or("-");
            let checks = if c.checks_total > 0 {
                format!("{}/{}", c.checks_passed, c.checks_total)
            } else {
                "-".to_string()
            };
            let clean_summary = c.summary.replace('|', "/").replace('\n', " ");
            md.push_str(&format!(
                "| `{}` | `{sha}` | `{engine}` | {} | {} | {checks} | {clean_summary} |\n",
                c.milestone_id, c.lead_reviews, c.dev_fixes
            ));
        }
        md.push('\n');
    }

    if let Some(ref cp) = latest_cp {
        md.push_str("## Latest Run Telemetry\n\n");
        md.push_str(&format!(
            "- **Lead calls:** {} (plan: {}, review: {})\n",
            cp.telemetry.codex_plan_calls + cp.telemetry.codex_review_calls,
            cp.telemetry.codex_plan_calls,
            cp.telemetry.codex_review_calls
        ));
        md.push_str(&format!(
            "- **Dev calls:** {} (impl: {}, corrections: {})\n",
            cp.telemetry.agy_impl_calls + cp.telemetry.agy_correction_calls,
            cp.telemetry.agy_impl_calls,
            cp.telemetry.agy_correction_calls
        ));
        let lead_tok = cp
            .telemetry
            .codex_reported_tokens
            .or(cp.telemetry.reported_total_tokens)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "not reported".to_string());
        let dev_tok = cp
            .telemetry
            .agy_reported_tokens
            .map(|v| v.to_string())
            .unwrap_or_else(|| "not reported".to_string());
        md.push_str(&format!(
            "- **Reported tokens:** Lead `{lead_tok}` · Dev `{dev_tok}`\n"
        ));
        md.push_str(&format!(
            "- **Elapsed:** {} ms\n\n",
            cp.telemetry.elapsed_ms
        ));
        md.push_str(
            "> Note: Local call counts and CLI-reported tokens are NOT provider quota percentages or billing cost.\n\n",
        );

        if !cp.checks.is_empty() {
            md.push_str("## Latest Owner-Approved Checks\n\n");
            for ch in &cp.checks {
                let mark = if ch.passed { "PASS" } else { "FAIL" };
                md.push_str(&format!(
                    "- **{}** (`{} {}`): `{mark}` (exit `{:?}`)\n",
                    ch.name,
                    ch.program,
                    ch.args.join(" "),
                    ch.exit_code
                ));
            }
            md.push('\n');
        }
    }

    if let Ok(commits) = log_oneline_since(worktree, None, 10)
        && !commits.is_empty()
    {
        md.push_str("## Recent Git Commits\n\n```text\n");
        for line in commits {
            md.push_str(&line);
            md.push('\n');
        }
        md.push_str("```\n\n");
    }

    md.push_str("## Safety Guarantees Enforced by `qtr`\n\n");
    md.push_str("- Strict argv-array process execution (zero shell interpolation)\n");
    md.push_str(
        "- Sandboxed Lead (`read-only` / `--mode plan --sandbox`) and Developer (`--sandbox`)\n",
    );
    md.push_str("- `allowed_paths` enforcement via `git status --porcelain=v1 -z -uall`\n");
    md.push_str("- Zero automatic `git push`, deployment, or bypass flags\n\n");
    md.push_str(concat!(
        "---\n*Generated by QTR v",
        env!("CARGO_PKG_VERSION"),
        " · Built by QT LabX*\n"
    ));
    md
}
