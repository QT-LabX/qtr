use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::CliArgs;
use crate::config::{
    AgyConfig, AgyLeadConfig, Budgets, CheckCommand, CodexConfig, Config, DevProvider,
    EngineConfig, EngineMode, EnginePreferences, GenericCliConfig, LeadProvider, MilestoneConfig,
    default_state_dir,
};
use crate::detect::{detect_project_stack, format_detected_checks_for_prompt};
use crate::engine::{LeadBackend, LeadEngine, LeadRequest};
use crate::error::{RunnerError, StopKind};
use crate::git::{current_branch, detect_repo_root};
use crate::limits::{QuotaInfo, fetch_agy_quota};
use crate::sanitize::sanitize_and_truncate;
use crate::schemas::{parse_codex_plan_turn, write_schema_files};
use crate::skills::{find_skill, format_skill_prompt_section};
use crate::state::{Checkpoint, find_latest_checkpoint, make_run_id};
use crate::ui::{AgentAccent, AgentMeterCard, StartupSpinner, Tone, Ui};

pub fn resolve_worktree_and_branch(
    args: &CliArgs,
) -> Result<(PathBuf, String, PathBuf), RunnerError> {
    let cwd = std::env::current_dir().map_err(|e| {
        RunnerError::new(StopKind::PreflightFailed, format!("cannot read cwd: {e}"))
    })?;
    let start = args.worktree.as_deref().unwrap_or(cwd.as_path());
    let worktree = detect_repo_root(start)?;
    let branch = match args.branch {
        Some(ref b) => b.clone(),
        None => current_branch(&worktree)?,
    };
    let state_dir = args
        .state_dir
        .clone()
        .unwrap_or_else(|| default_state_dir(&worktree));
    Ok((worktree, branch, state_dir))
}

/// Resolves a Git repository if available, OR gracefully falls back to the target directory
/// itself (`is_git = false`, `branch = "(no-git)"`) so interactive `qtr` can launch from any
/// empty or greenfield folder without requiring `git init` first.
pub fn resolve_workspace_or_git(
    args: &CliArgs,
) -> Result<(PathBuf, String, PathBuf, bool), RunnerError> {
    if let Ok((wt, br, sd)) = resolve_worktree_and_branch(args) {
        return Ok((wt, br, sd, true));
    }
    let cwd = std::env::current_dir().map_err(|e| {
        RunnerError::new(StopKind::PreflightFailed, format!("cannot read cwd: {e}"))
    })?;
    let start = args.worktree.as_deref().unwrap_or(cwd.as_path());
    if !start.is_dir() {
        return Err(RunnerError::new(
            StopKind::PreflightFailed,
            format!("workspace directory does not exist: {}", start.display()),
        ));
    }
    let workspace = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let branch = args
        .branch
        .clone()
        .unwrap_or_else(|| "(no-git)".to_string());
    let state_dir = args
        .state_dir
        .clone()
        .unwrap_or_else(|| default_state_dir(&workspace));
    Ok((workspace, branch, state_dir, false))
}

pub fn run_init(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let (worktree, branch, state_dir) = resolve_worktree_and_branch(args)?;
    let out_path = args
        .out_file
        .clone()
        .unwrap_or_else(|| state_dir.join("roadmap.toml"));

    if out_path.exists() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "refusing to overwrite existing roadmap file: {}",
                out_path.display()
            ),
        ));
    }

    let detected = detect_project_stack(&worktree);
    let checks = if detected.checks.len() > 1 {
        detected.checks
    } else {
        vec![CheckCommand {
            name: "replace-me".to_string(),
            program: "true".to_string(),
            args: Vec::new(),
            cwd: None,
            parallel_group: None,
            read_only: false,
        }]
    };
    let mut engine_cfg = EngineConfig::default();
    if let Some(ref raw) = args.engine {
        engine_cfg.set_mode(EngineMode::parse_str(raw)?);
    } else if args.no_codex {
        engine_cfg.set_mode(EngineMode::NoCodex);
    }
    let mut agy_lead_cfg = AgyLeadConfig::default();
    if let Some(ref b) = args.agy_bin {
        agy_lead_cfg.bin = b.clone();
    }
    if let Some(ref m) = args.lead_model
        && engine_cfg.mode == EngineMode::AgySolo
    {
        agy_lead_cfg.model = m.clone();
    }
    if let Some(ref e) = args.lead_effort
        && engine_cfg.mode == EngineMode::AgySolo
    {
        agy_lead_cfg.effort = e.clone();
    }

    let mut cfg = Config {
        worktree_path: worktree.clone(),
        expected_branch: branch.clone(),
        state_dir: state_dir.clone(),
        allow_local_commit: false,
        engine: engine_cfg,
        budgets: Budgets::default(),
        codex: CodexConfig::default(),
        agy_lead: agy_lead_cfg,
        agy: AgyConfig::default(),
        claude: GenericCliConfig::claude_default(),
        gemini: GenericCliConfig::gemini_default(),
        milestones: vec![MilestoneConfig {
            id: "M01-starter".to_string(),
            title: "Replace with first approved milestone".to_string(),
            goal: "Describe the scoped goal clearly.".to_string(),
            instructions: "Edit only allowed_paths and keep changes minimal.".to_string(),
            allowed_paths: vec!["src/".to_string()],
            subagent_hint: Some(
                "Split read-only exploration and focused edits if helpful.".to_string(),
            ),
            qa_gate: false,
            checks,
        }],
    };
    if let Some(ref b) = args.codex_bin {
        cfg.codex.bin = b.clone();
    }
    if let Some(ref b) = args.agy_bin {
        cfg.agy.bin = b.clone();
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

    cfg.save_toml(&out_path)?;
    ui.banner(
        concat!("qtr v", env!("CARGO_PKG_VERSION"), " · Initialized"),
        &[
            format!("Repo    : {}", worktree.display()),
            format!("Branch  : {branch}"),
            format!("Engine  : {}", cfg.engine.mode.as_str()),
            format!(
                "Stacks  : {}",
                if detected.stacks.is_empty() {
                    "generic".to_string()
                } else {
                    detected.stacks.join(", ")
                }
            ),
            format!("State   : {}", state_dir.display()),
            format!("Roadmap : {}", out_path.display()),
        ],
    );
    for w in &detected.warnings {
        println!("  {} {}", ui.amber("!"), ui.muted(w));
    }
    ui.print_config_roadmap(&cfg);
    println!(
        "\nNext:\n  qtr run --config {}          # dry-run\n  qtr run --config {} --execute # execute",
        out_path.display(),
        out_path.display()
    );
    Ok(())
}

pub fn run_plan(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let (worktree, branch, state_dir) = resolve_worktree_and_branch(args)?;
    let out_path = args
        .out_file
        .clone()
        .unwrap_or_else(|| state_dir.join("roadmap.toml"));

    let prefs = EnginePreferences::load(&state_dir);
    let mut engine_cfg = EngineConfig::default();
    if let Some(ref raw) = args.engine {
        engine_cfg.set_mode(EngineMode::parse_str(raw)?);
    } else if args.no_codex {
        engine_cfg.set_mode(EngineMode::NoCodex);
    } else if let Some(m) = prefs.as_ref().and_then(|p| p.mode) {
        engine_cfg.set_mode(m);
    }
    if let Some(ref raw_lp) = args.lead_provider {
        engine_cfg.lead_provider = LeadProvider::parse_str(raw_lp)?;
    } else if let Some(lp) = prefs.as_ref().and_then(|p| p.lead_provider)
        && engine_cfg.mode == EngineMode::Dual
    {
        engine_cfg.lead_provider = lp;
    }
    let lead_backend = LeadBackend::from_engine(engine_cfg.mode, engine_cfg.lead_provider)
        .ok_or_else(|| {
            RunnerError::new(
                StopKind::ConfigError,
                "interactive planning requires `dual` or `agy-solo` engine mode (not `no-codex`)",
            )
        })?;

    let mut codex_cfg = CodexConfig::default();
    if let Some(ref b) = args.codex_bin {
        codex_cfg.bin = b.clone();
    }
    if let Some(ref m) = args.codex_model {
        codex_cfg.model = m.clone();
    }
    let mut agy_lead_cfg = AgyLeadConfig::default();
    if let Some(ref b) = args.agy_bin {
        agy_lead_cfg.bin = b.clone();
    }
    if lead_backend == LeadBackend::AgyPlan {
        if let Some(ref m) = args.lead_model {
            let lower = m.trim().to_ascii_lowercase();
            let is_openai = lower.starts_with("gpt-")
                || lower.starts_with("codex-")
                || lower == "o1"
                || lower == "o3"
                || lower.starts_with("o3-")
                || lower.starts_with("o4-");
            if !is_openai {
                agy_lead_cfg.model = m.clone();
            }
        }
        if let Some(ref e) = args.lead_effort {
            agy_lead_cfg.effort = e.clone();
        }
    } else if let Some(ref m) = args.lead_model {
        codex_cfg.model = m.clone();
    }
    let mut agy_cfg = AgyConfig::default();
    if let Some(ref b) = args.agy_bin {
        agy_cfg.bin = b.clone();
    }
    if let Some(ref m) = args.agy_model {
        agy_cfg.model = m.clone();
    }
    if let Some(ref m) = args.dev_model {
        agy_cfg.model = m.clone();
    }

    let tmp_cfg = Config {
        worktree_path: worktree.clone(),
        expected_branch: branch.clone(),
        state_dir: state_dir.clone(),
        allow_local_commit: false,
        engine: engine_cfg.clone(),
        budgets: Budgets::default(),
        codex: codex_cfg.clone(),
        agy_lead: agy_lead_cfg.clone(),
        agy: agy_cfg.clone(),
        claude: GenericCliConfig::claude_default(),
        gemini: GenericCliConfig::gemini_default(),
        milestones: Vec::new(),
    };
    let mut claude_cfg = GenericCliConfig::claude_default();
    if let Some(ref b) = args.claude_bin {
        claude_cfg.bin = b.clone();
    }
    let mut gemini_cfg = GenericCliConfig::gemini_default();
    if let Some(ref b) = args.gemini_bin {
        gemini_cfg.bin = b.clone();
    }
    if lead_backend == LeadBackend::ClaudePlan
        && let Some(ref m) = args.lead_model
    {
        claude_cfg.model = Some(m.clone());
    }
    if lead_backend == LeadBackend::GeminiPlan
        && let Some(ref m) = args.lead_model
    {
        gemini_cfg.model = Some(m.clone());
    }
    let lead = LeadEngine::new(lead_backend, codex_cfg.clone(), agy_lead_cfg.clone())
        .with_generic_clis(claude_cfg.clone(), gemini_cfg.clone());
    let lead_model = lead.active_model(None);
    let lead_name = lead_backend.display_name();

    if !args.execute {
        let preview_cmd = lead.preview_command(
            &tmp_cfg,
            &worktree,
            &state_dir.join("schemas/codex_roadmap.schema.json"),
            &state_dir.join("codex-roadmap-<turn>.last.json"),
            None,
        );
        ui.banner(
            "qtr v0.3 · PLAN DRY RUN (no model calls)",
            &[
                format!("Repo    : {}", worktree.display()),
                format!("Branch  : {branch}"),
                format!("Engine  : {} ({lead_name})", engine_cfg.mode.as_str()),
                format!("Out     : {}", out_path.display()),
                format!("Turns   : up to {}", args.max_plan_turns),
                format!("Lead    : {preview_cmd}"),
            ],
        );
        println!("\nPass --execute to start the interactive {lead_name} roadmap chat.");
        return Ok(());
    }

    let skill_section = match args.skill {
        Some(ref name) => {
            let s = find_skill(&worktree, name)?;
            format_skill_prompt_section(&s)
        }
        None => String::new(),
    };
    let detected = detect_project_stack(&worktree);
    let detected_hint = format_detected_checks_for_prompt(&detected);

    fs::create_dir_all(&state_dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("create state dir {}: {e}", state_dir.display()),
        )
    })?;
    let schemas = write_schema_files(&state_dir.join("schemas"))?;

    ui.banner(
        &format!("qtr v0.3 · Interactive {lead_name} Roadmap Planner"),
        &[
            format!("Repo    : {}", worktree.display()),
            format!("Branch  : {branch}"),
            format!("Engine  : {}", engine_cfg.mode.as_str()),
            format!("Model   : {lead_model} (read-only)"),
            format!(
                "Turns   : max {} (no code edits during planning)",
                args.max_plan_turns
            ),
        ],
    );

    let stdin = io::stdin();
    let mut reader = stdin.lock();

    let initial_goal = match args.goal {
        Some(ref g) if !g.trim().is_empty() => {
            println!("\nOwner goal: {}", g.trim());
            g.trim().to_string()
        }
        _ => read_user_line(&mut reader, "\nDescribe what you want built in this repo: ")?,
    };
    if initial_goal.is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            "initial goal must not be empty",
        ));
    }

    let mut transcript = vec![format!("Owner: {initial_goal}")];
    let run_id = make_run_id();
    let mut approved_milestones: Option<(String, Vec<MilestoneConfig>)> = None;

    for turn_num in 1..=args.max_plan_turns {
        let prompt = build_roadmap_chat_prompt(
            lead_name,
            &worktree,
            &branch,
            &detected_hint,
            &skill_section,
            &transcript,
        );
        let last_msg_path = state_dir.join(format!("codex-roadmap-{run_id}-{turn_num}.last.json"));

        ui.step_lead(
            lead_backend.role(),
            &format!("PLAN TURN {turn_num}/{}", args.max_plan_turns),
            &lead_model,
            "thinking in read-only sandbox…",
        );

        let resp = lead.invoke(
            LeadRequest {
                role_label: &format!("{lead_name} planner"),
                prompt: &prompt,
                schema_path: &schemas.codex_roadmap,
                worktree: &worktree,
                last_msg_path: Some(&last_msg_path),
                lead_conversation_id: None,
                model_override: None,
                images: &[],
                timeout: Duration::from_secs(120),
                initial_activity: &format!(
                    "thinking… (plan turn {turn_num}/{})",
                    args.max_plan_turns
                ),
            },
            ui,
        )?;

        let parsed = parse_codex_plan_turn(&resp.json_payload)?;
        if parsed.status == "ask" {
            let question = parsed.question.unwrap_or_default();
            ui.reply_block(&format!("{lead_name} (QUESTION)"), &question, true);
            transcript.push(format!("Lead asked: {question}"));

            let answer = read_user_line(&mut reader, "\nYour answer (or 'quit' to cancel): ")?;
            if answer.is_empty() || answer.eq_ignore_ascii_case("quit") {
                return Err(RunnerError::new(
                    StopKind::Interrupted,
                    "planning cancelled by owner",
                ));
            }
            transcript.push(format!("Owner: {answer}"));
            continue;
        }

        // status == "roadmap"
        ui.reply_block(
            &format!("{lead_name} (PROPOSED ROADMAP)"),
            &parsed.summary,
            true,
        );
        approved_milestones = Some((parsed.summary, parsed.milestones));
        break;
    }

    let Some((_summary, milestones)) = approved_milestones else {
        return Err(RunnerError::new(
            StopKind::BudgetExhausted,
            format!(
                "max_plan_turns ({}) reached before roadmap was finalized",
                args.max_plan_turns
            ),
        ));
    };

    ui.roadmap_table(&milestones, &[], None);
    println!("\n{}", ui.bold("Owner Approval Required"));
    println!("Review every milestone, allowed_paths, and check command above.");
    let confirm = read_user_line(
        &mut reader,
        "Type APPROVE (or y) to save this locked roadmap, anything else to discard: ",
    )?;
    if confirm != "APPROVE" && !confirm.eq_ignore_ascii_case("y") {
        println!("Roadmap discarded (nothing saved).");
        return Ok(());
    }

    let count = milestones.len() as u32;
    let roadmap_cfg = Config {
        worktree_path: worktree,
        expected_branch: branch,
        state_dir,
        allow_local_commit: false,
        engine: engine_cfg,
        budgets: Budgets {
            max_milestones_per_run: count,
            max_codex_plans: 1,
            max_codex_reviews_per_milestone: 3,
            max_agy_corrections: 4,
            max_model_calls: count.saturating_mul(6).max(6),
            wall_clock_timeout_secs: 1800,
            command_timeout_secs: 240,
            max_reported_tokens: None,
            min_remaining_quota_pct: None,
        },
        codex: codex_cfg,
        agy_lead: agy_lead_cfg,
        agy: agy_cfg,
        claude: claude_cfg,
        gemini: gemini_cfg,
        milestones,
    };
    roadmap_cfg.save_toml(&out_path)?;
    ui.step_rust(
        "ROADMAP SAVED",
        &format!("{} ({count} approved milestone(s))", out_path.display()),
        true,
    );
    println!(
        "\nRun next:\n  qtr run --config {}          # dry-run\n  qtr run --config {} --execute # execute",
        out_path.display(),
        out_path.display()
    );
    Ok(())
}

pub fn run_status(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let state_dir = match args.state_dir {
        Some(ref d) => d.clone(),
        None => {
            let (worktree, _branch, sd) = resolve_worktree_and_branch(args)?;
            let _ = worktree;
            sd
        }
    };
    let latest = find_latest_checkpoint(&state_dir).ok_or_else(|| {
        RunnerError::new(
            StopKind::PreflightFailed,
            format!("no checkpoints found in {}", state_dir.display()),
        )
    })?;
    let cp = Checkpoint::load(&latest)?;
    ui.print_status_card(&cp, &latest);

    let roadmap_path = args
        .config
        .clone()
        .unwrap_or_else(|| state_dir.join("roadmap.toml"));
    if roadmap_path.exists()
        && let Ok(cfg) = Config::load(&roadmap_path)
    {
        ui.roadmap_table(
            &cfg.milestones,
            &cp.completed_milestones,
            cp.milestone_id.as_deref(),
        );
    }
    Ok(())
}

pub fn run_limits(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let cwd = std::env::current_dir().map_err(|e| {
        RunnerError::new(StopKind::PreflightFailed, format!("cannot read cwd: {e}"))
    })?;
    let (worktree, state_dir, cfg_opt) = if let Some(ref cfg_path) = args.config {
        let cfg = Config::load(cfg_path)?;
        let wt = args
            .worktree
            .clone()
            .unwrap_or_else(|| cfg.worktree_path.clone());
        let sd = args
            .state_dir
            .clone()
            .unwrap_or_else(|| cfg.state_dir.clone());
        (wt, sd, Some(cfg))
    } else {
        let (wt, _branch, sd) = resolve_worktree_and_branch(args)?;
        let roadmap = sd.join("roadmap.toml");
        let cfg = if roadmap.exists() {
            Config::load(&roadmap).ok()
        } else {
            None
        };
        (wt, sd, cfg)
    };

    let engine_mode = if let Some(ref raw) = args.engine {
        EngineMode::parse_str(raw).unwrap_or(EngineMode::Dual)
    } else if args.no_codex {
        EngineMode::NoCodex
    } else if let Some(ref cfg) = cfg_opt {
        cfg.engine.mode
    } else if let Some(saved) = EnginePreferences::load(&state_dir).and_then(|p| p.mode) {
        saved
    } else {
        EngineMode::Dual
    };

    let codex_model = args
        .codex_model
        .clone()
        .or_else(|| cfg_opt.as_ref().map(|c| c.codex.model.clone()))
        .unwrap_or_else(|| "gpt-6.1-terra".to_string());
    let agy_bin = args
        .agy_bin
        .clone()
        .or_else(|| cfg_opt.as_ref().map(|c| c.agy.bin.clone()))
        .unwrap_or_else(|| "agy".to_string());
    let agy_model = args
        .dev_model
        .clone()
        .or_else(|| args.agy_model.clone())
        .or_else(|| cfg_opt.as_ref().map(|c| c.agy.model.clone()))
        .unwrap_or_else(|| "gemini-helium".to_string());
    let agy_lead_model = args
        .lead_model
        .clone()
        .or_else(|| cfg_opt.as_ref().map(|c| c.agy_lead.model.clone()))
        .unwrap_or_else(|| agy_model.clone());

    let latest_cp = find_latest_checkpoint(&state_dir).and_then(|p| Checkpoint::load(&p).ok());
    let codex_calls = latest_cp
        .as_ref()
        .map(|c| c.telemetry.codex_plan_calls + c.telemetry.codex_review_calls)
        .unwrap_or(0);
    let agy_calls = latest_cp
        .as_ref()
        .map(|c| c.telemetry.agy_impl_calls + c.telemetry.agy_correction_calls)
        .unwrap_or(0);
    let total_tokens = latest_cp
        .as_ref()
        .and_then(|c| c.telemetry.reported_total_tokens);
    let codex_quota = latest_cp
        .as_ref()
        .and_then(|c| c.telemetry.codex_quota.clone())
        .or_else(|| {
            Some(QuotaInfo::unavailable(
                "codex-cli",
                "no standalone quota CLI",
            ))
        });

    let agy_quota = if args.execute {
        let dir = if worktree.is_dir() {
            worktree.as_path()
        } else {
            cwd.as_path()
        };
        let spinner = StartupSpinner::start(ui, "fetching live AGY account quota…");
        let fetched = fetch_agy_quota(&agy_bin, dir, Duration::from_secs(35));
        spinner.finish();
        Some(fetched)
    } else {
        latest_cp
            .as_ref()
            .and_then(|c| c.telemetry.agy_quota.clone())
    };

    let mode_label = if args.execute {
        "LIMITS · LIVE"
    } else {
        "LIMITS · LOCAL"
    };
    let tone = if args.execute { Tone::Ok } else { Tone::Info };
    let mut header_meta = vec![
        ("Repo", worktree.display().to_string()),
        ("Engine", engine_mode.as_str().to_string()),
        ("State", state_dir.display().to_string()),
        (
            "AGY probe",
            if args.execute {
                format!("{agy_bin} usage --output-format json")
            } else {
                "skipped (pass --execute to query live `agy usage`)".to_string()
            },
        ),
    ];
    if engine_mode != EngineMode::AgySolo {
        header_meta.push((
            "Codex CLI",
            "no standalone `codex usage` subcommand; shows local caps + JSONL rate_limits"
                .to_string(),
        ));
    }
    ui.header(mode_label, tone, &header_meta);

    let saved_prefs = EnginePreferences::load(&state_dir);
    let lead_provider = args
        .lead_provider
        .as_deref()
        .and_then(|s| LeadProvider::parse_str(s).ok())
        .or_else(|| cfg_opt.as_ref().map(|c| c.engine.lead_provider))
        .or_else(|| saved_prefs.as_ref().and_then(|p| p.lead_provider))
        .unwrap_or(match engine_mode {
            EngineMode::AgySolo => LeadProvider::Agy,
            _ => LeadProvider::Codex,
        });
    let dev_provider = args
        .dev_provider
        .as_deref()
        .and_then(|s| DevProvider::parse_str(s).ok())
        .or_else(|| cfg_opt.as_ref().map(|c| c.engine.dev_provider))
        .or_else(|| saved_prefs.as_ref().and_then(|p| p.dev_provider))
        .unwrap_or(DevProvider::Agy);

    let buckets = agy_quota
        .as_ref()
        .map(|q| q.buckets.clone())
        .unwrap_or_default();
    let right = AgentMeterCard {
        title: if engine_mode == EngineMode::AgySolo {
            "AGY-DEV".to_string()
        } else {
            match dev_provider {
                DevProvider::Agy => "AGY".to_string(),
                DevProvider::Claude => "CLAUDE".to_string(),
                DevProvider::Gemini => "GEMINI".to_string(),
            }
        },
        subtitle: agy_model.to_uppercase(),
        accent: AgentAccent::Agy,
        calls_used: agy_calls,
        calls_cap: cfg_opt
            .as_ref()
            .map(|c| c.milestones.len() as u32 * (1 + c.budgets.max_agy_corrections)),
        tokens_reported: None,
        tokens_cap: None,
        quota: agy_quota,
        quota_hint: "pass --execute to query".to_string(),
    };

    if engine_mode == EngineMode::Dual {
        let (lead_title, lead_subtitle, lead_accent, lead_quota, lead_hint) = match lead_provider {
            LeadProvider::Codex => (
                "CODEX".to_string(),
                codex_model.to_uppercase(),
                AgentAccent::Codex,
                codex_quota,
                "not exposed by CLI".to_string(),
            ),
            LeadProvider::Agy => (
                "AGY-LEAD".to_string(),
                format!("{} (PLAN/RO)", agy_lead_model.to_uppercase()),
                AgentAccent::AgyLead,
                None,
                "shares AGY quota pool".to_string(),
            ),
            LeadProvider::Claude => (
                "CLAUDE-LEAD".to_string(),
                "PLAN MODE (RO)".to_string(),
                AgentAccent::Codex,
                None,
                "not exposed by CLI".to_string(),
            ),
            LeadProvider::Gemini => (
                "GEMINI-LEAD".to_string(),
                "SANDBOX (RO)".to_string(),
                AgentAccent::Codex,
                None,
                "not exposed by CLI".to_string(),
            ),
        };
        let left = AgentMeterCard {
            title: lead_title,
            subtitle: lead_subtitle,
            accent: lead_accent,
            calls_used: codex_calls,
            calls_cap: cfg_opt.as_ref().map(|c| {
                c.budgets.max_codex_plans
                    + c.budgets.max_codex_reviews_per_milestone * c.milestones.len() as u32
            }),
            tokens_reported: total_tokens,
            tokens_cap: cfg_opt.as_ref().and_then(|c| c.budgets.max_reported_tokens),
            quota: lead_quota,
            quota_hint: lead_hint,
        };
        ui.limits_panel(&left, &right);
    } else {
        ui.single_limit_card(&right);
    }
    if !buckets.is_empty() {
        ui.quota_buckets_card(&buckets);
    }
    println!(
        "\n  {}",
        ui.muted("Note: Call counts and reported tokens are local telemetry, not billing cost.")
    );
    Ok(())
}

fn read_user_line<R: BufRead>(reader: &mut R, prompt: &str) -> Result<String, RunnerError> {
    print!("{prompt}");
    io::stdout()
        .flush()
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("flush stdout: {e}")))?;
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("read stdin: {e}")))?;
    if n == 0 {
        return Ok(String::new());
    }
    Ok(line.trim().to_string())
}

fn build_roadmap_chat_prompt(
    lead_name: &str,
    worktree: &Path,
    branch: &str,
    detected_hint: &str,
    skill_section: &str,
    transcript: &[String],
) -> String {
    let history = sanitize_and_truncate(&transcript.join("\n"), 4096);
    format!(
        "You are {lead_name}, the read-only technical lead helping the owner plan a coding roadmap.\n\
Repository: {} (branch: {branch})\n\
Do NOT edit files or run AGY. Use read-only inspection only.\n\
LANGUAGE RULE: Never use Sinhala Unicode script (U+0D80-U+0DFF). Use plain English or Singlish (Latin letters) for all titles, goals, instructions, questions, and summaries.\n\
{detected_hint}\
If key requirements are ambiguous, return JSON with status=\"ask\" and one focused question.\n\
When clear, return JSON with status=\"roadmap\", a concise summary, and ordered milestones.\n\
Rules for every milestone:\n\
- id: ASCII letters/digits/'-'/'_' (e.g. M01-feature)\n\
- allowed_paths: relative paths or dir prefixes only (no '..', no absolute paths, no globs)\n\
- checks: explicit {{name, program, args}} argv arrays (NO shell strings)\n\
- subagent_hint: optional guidance for splitting read-only research / scoped edits in AGY\
{skill_section}\n\n\
Conversation so far:\n{history}\n",
        worktree.display()
    )
}
