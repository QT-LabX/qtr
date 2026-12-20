mod agents;
mod audit;
mod chat;
mod cli;
mod completions;
mod config;
mod detect;
mod doctor;
mod engine;
mod error;
mod failover;
mod git;
mod github_pr;
mod images;
mod limits;
mod memory;
mod pkg;
mod plan;
mod platform;
mod policy;
mod process;
mod prompt;
mod providers;
mod report;
mod sanitize;
mod schemas;
mod services;
mod shell;
mod skills;
mod state;
mod ui;
mod update;
mod workflow;
mod worktree;

use std::path::PathBuf;
use std::process::ExitCode;

use crate::cli::{CliArgs, Command};
use crate::config::{Config, DevProvider, EngineMode, EnginePreferences, LeadProvider};
use crate::error::{RunnerError, StopKind};
use crate::ui::{Tone, Ui};

fn main() -> ExitCode {
    process::install_signal_handlers();

    let args = match CliArgs::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}");
            return ExitCode::from(e.kind.exit_code() as u8);
        }
    };

    if args.help {
        print!("{}", CliArgs::usage());
        return ExitCode::SUCCESS;
    }

    if args.version {
        println!("qtr {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    let ui = Ui::auto(args.no_color);

    let result = match args.command {
        Command::Shell => shell::run_shell(&args, ui),
        Command::Init => plan::run_init(&args, ui),
        Command::Plan => plan::run_plan(&args, ui),
        Command::Status => plan::run_status(&args, ui),
        Command::Limits => plan::run_limits(&args, ui),
        Command::Doctor => doctor::run_doctor(&args, ui),
        Command::Report => report::run_report(&args, ui),
        Command::Diff => run_diff_command(&args, ui),
        Command::Rollback => run_rollback_command(&args, ui),
        Command::Update => update::run_update_command(&args, ui),
        Command::Completions => completions::run_completions(args.completion_shell.as_deref()),
        Command::Audit => {
            let (_wt, _br, state_dir) = match plan::resolve_worktree_and_branch(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("Stopped: {e}");
                    return ExitCode::from(e.kind.exit_code() as u8);
                }
            };
            audit::run_audit_command(&state_dir, args.sub_args.first().map(String::as_str), ui)
        }
        Command::Policy => {
            let (worktree, _br, _sd) = match plan::resolve_worktree_and_branch(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("Stopped: {e}");
                    return ExitCode::from(e.kind.exit_code() as u8);
                }
            };
            policy::run_policy_command(&worktree, args.sub_args.first().map(String::as_str), ui)
        }
        Command::Worktree => {
            let (worktree, _br, state_dir) = match plan::resolve_worktree_and_branch(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("Stopped: {e}");
                    return ExitCode::from(e.kind.exit_code() as u8);
                }
            };
            worktree::run_worktree_command(
                &worktree,
                &state_dir,
                args.sub_args.first().map(String::as_str),
                args.sub_args.get(1).map(String::as_str),
                args.execute,
                ui,
            )
        }
        Command::Pr => {
            let (worktree, branch, state_dir) = match plan::resolve_worktree_and_branch(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("Stopped: {e}");
                    return ExitCode::from(e.kind.exit_code() as u8);
                }
            };
            github_pr::run_pr_command(
                &worktree,
                &state_dir,
                &branch,
                &args.sub_args,
                args.execute,
                ui,
            )
        }
        Command::Pkg => {
            let (worktree, _branch, state_dir, _is_git) =
                match plan::resolve_workspace_or_git(&args) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("Stopped: {e}");
                        return ExitCode::from(e.kind.exit_code() as u8);
                    }
                };
            pkg::run_pkg_command(&worktree, &state_dir, &args.sub_args, args.execute, ui)
        }
        Command::Run => run_command(&args, ui),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Stopped: {e}");
            ExitCode::from(e.kind.exit_code() as u8)
        }
    }
}

fn run_command(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let config_path = resolve_config_path(args)?;
    let mut cfg = Config::load(&config_path)?;
    if let Some(prefs) = EnginePreferences::load(&cfg.state_dir)
        && args.engine.is_none()
        && !args.no_codex
        && cfg.engine.mode == EngineMode::Dual
        && let Some(mode) = prefs.mode
    {
        // Only apply persisted mode when the config hasn't explicitly chosen a non-default mode.
        if mode != EngineMode::Dual {
            cfg.engine.set_mode(mode);
        }
    }
    if let Some(ref raw_engine) = args.engine {
        cfg.engine.set_mode(EngineMode::parse_str(raw_engine)?);
    } else if args.no_codex {
        cfg.engine.set_mode(EngineMode::NoCodex);
    }
    if let Some(ref lp) = args.lead_provider {
        cfg.engine.lead_provider = LeadProvider::parse_str(lp)?;
    }
    if let Some(ref dp) = args.dev_provider {
        cfg.engine.dev_provider = DevProvider::parse_str(dp)?;
    }
    if let Some(ref b) = args.codex_bin {
        cfg.codex.bin = b.clone();
    }
    if let Some(ref b) = args.agy_bin {
        cfg.agy.bin = b.clone();
        cfg.agy_lead.bin = b.clone();
    }
    if let Some(ref b) = args.claude_bin {
        cfg.claude.bin = b.clone();
    }
    if let Some(ref b) = args.gemini_bin {
        cfg.gemini.bin = b.clone();
    }
    if let Some(ref m) = args.codex_model {
        cfg.codex.model = m.clone();
    }
    if let Some(ref m) = args.agy_model {
        cfg.agy.model = m.clone();
    }
    if let Some(ref m) = args.dev_model {
        cfg.agy.model = m.clone();
    }
    if let Some(ref m) = args.lead_model {
        match cfg.engine.mode {
            EngineMode::AgySolo => cfg.agy_lead.model = m.clone(),
            _ => cfg.codex.model = m.clone(),
        }
    }
    if let Some(ref eff) = args.lead_effort {
        match cfg.engine.mode {
            EngineMode::AgySolo => cfg.agy_lead.effort = eff.clone(),
            _ => cfg.codex.reasoning_effort = eff.clone(),
        }
    }
    cfg.validate()?;

    let outcome = workflow::run(args, &cfg, ui)?;
    if let Some(err) = outcome.stop_error {
        return Err(err);
    }
    Ok(())
}

fn run_diff_command(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let (worktree, branch, state_dir) = plan::resolve_worktree_and_branch(args)?;
    let target = args
        .target_ref
        .clone()
        .or_else(|| {
            state::find_latest_checkpoint(&state_dir)
                .and_then(|p| state::Checkpoint::load(&p).ok())
                .map(|cp| cp.starting_head)
        })
        .unwrap_or_else(|| "HEAD".to_string());
    let stat = git::diff_stat_since(&worktree, &target)?;
    let commits = git::log_oneline_since(&worktree, Some(&target), 20).unwrap_or_default();

    ui.header(
        "DIFF INSPECTOR",
        Tone::Info,
        &[
            ("Repo", worktree.display().to_string()),
            ("Branch", branch),
            ("Base ref", target),
        ],
    );
    if stat.trim().is_empty() && commits.is_empty() {
        println!("\n  {}", ui.muted("No changes since base ref."));
    } else {
        if !commits.is_empty() {
            println!("\n  {}", ui.bold("COMMITS"));
            for c in commits {
                println!("  {} {}", ui.agy("●"), ui.muted(&c));
            }
        }
        if !stat.trim().is_empty() {
            println!("\n  {}", ui.bold("DIFF STAT"));
            for line in stat.lines() {
                println!("  {}", ui.fg(line));
            }
        }
    }
    Ok(())
}

fn run_rollback_command(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let (worktree, branch, state_dir) = plan::resolve_worktree_and_branch(args)?;
    let target = args
        .target_ref
        .clone()
        .or_else(|| {
            state::find_latest_checkpoint(&state_dir)
                .and_then(|p| state::Checkpoint::load(&p).ok())
                .map(|cp| cp.starting_head)
        })
        .unwrap_or_else(|| "HEAD".to_string());

    let plan = git::rollback_safe(&worktree, &target, args.execute)?;
    let label = if plan.executed {
        "ROLLBACK APPLIED"
    } else {
        "ROLLBACK DRY RUN"
    };
    let tone = if plan.executed { Tone::Ok } else { Tone::Warn };
    ui.header(
        label,
        tone,
        &[
            ("Repo", worktree.display().to_string()),
            ("Branch", branch),
            ("Target ref", plan.target_ref),
            (
                "Backup ref",
                plan.backup_branch
                    .unwrap_or_else(|| "(created on --execute)".to_string()),
            ),
        ],
    );
    println!(
        "\n  {} commit(s) to revert: {}",
        plan.commits_to_revert.len(),
        if plan.commits_to_revert.is_empty() {
            "none".to_string()
        } else {
            plan.commits_to_revert
                .iter()
                .map(|s| ui::short_sha(s))
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    println!(
        "  {} tracked modified file(s): {}",
        plan.tracked_dirty.len(),
        if plan.tracked_dirty.is_empty() {
            "none".to_string()
        } else {
            plan.tracked_dirty.join(", ")
        }
    );
    if !plan.untracked_preserved.is_empty() {
        println!(
            "  {} untracked file(s) preserved safely: {}",
            plan.untracked_preserved.len(),
            plan.untracked_preserved.join(", ")
        );
    }
    if !plan.executed {
        println!("\n  Pass --execute to create backup branch and apply safe revert.");
    }
    Ok(())
}

fn resolve_config_path(args: &CliArgs) -> Result<PathBuf, RunnerError> {
    if let Some(ref path) = args.config {
        return Ok(path.clone());
    }
    let (worktree, _branch, state_dir) = plan::resolve_worktree_and_branch(args)?;
    let local_cfg = worktree.join("qtr.toml");
    if local_cfg.exists() {
        return Ok(local_cfg);
    }
    let state_cfg = state_dir.join("roadmap.toml");
    if state_cfg.exists() {
        return Ok(state_cfg);
    }
    Err(RunnerError::new(
        StopKind::ConfigError,
        format!(
            "no config found (checked --config, {}, {}). Run `qtr init` or `qtr plan` first.",
            local_cfg.display(),
            state_cfg.display()
        ),
    ))
}
