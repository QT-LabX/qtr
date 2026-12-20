use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::chat::{
    ApprovalPolicy, DEFAULT_MAX_PARALLEL_SUBAGENTS, DEFAULT_SUBAGENT_TIMEOUT_SECS,
    MAX_DEBATE_ROUNDS, MAX_SUBAGENTS, SubagentOutcome, retry_single_agy_subagent,
    run_lead_chat_turn, run_lead_debate_step, run_lead_permission_review,
    run_parallel_agy_discussion, run_parallel_agy_followups,
};
use crate::cli::{CliArgs, Command};
use crate::config::{
    AgyConfig, AgyLeadConfig, CheckCommand, CodexConfig, Config, DevProvider, EngineMode,
    EnginePreferences, GenericCliConfig, LeadProvider, SessionAccess,
};
use crate::detect::detect_project_stack;
use crate::doctor::run_doctor;
use crate::engine::{LeadBackend, LeadEngine};
use crate::error::RunnerError;
use crate::git;
use crate::limits::fetch_agy_models;
use crate::memory::{MemoryKind, RepoMemory};
use crate::plan::{resolve_worktree_and_branch, run_init, run_limits, run_plan, run_status};
use crate::process::{clear_interrupted, run_command_bounded};
use crate::prompt::{HintContext, LineInput, read_line_with_hints};
use crate::providers::{CliKind, DetectedCli, discover_installed_clis};
use crate::report::run_report;
use crate::sanitize::sanitize_failure_snippet;
use crate::schemas::SubagentBrief;
use crate::services::{ServiceManager, ServiceState};
use crate::skills::{
    LocalSkillSearchHit, SkillPack, SkillRoutingMode, SkillSource, discover_external_local_skills,
    discover_skills, enabled_skills as list_enabled_skills, fetch_https_markdown, find_skill,
    install_skill_markdown, is_skill_enabled, parse_skill_markdown, remove_skill_file,
    repo_skills_dir, resolve_github_skill_raw_urls, scaffold_skill_template, search_local_skills,
    search_online_skills, user_skills_dir,
};
use crate::state::find_latest_checkpoint;
use crate::ui::{AgentRole, StartupSpinner, Tone, Ui, short_sha};
use crate::workflow;

/// Launches the interactive `qtr` session: probes local CLIs on startup, lets the user pick
/// `dual` (`Codex + AGY`) or `agy-solo` (`AGY-Lead + AGY-Dev`), supports natural multi-turn chat,
/// multi-round looping discussions, reusable skill packs, and built-in tools.
pub fn run_shell(base_args: &CliArgs, mut ui: Ui) -> Result<(), RunnerError> {
    let boot_spinner = StartupSpinner::start(ui, "initializing workspace & git context…");
    let (worktree, branch, state_dir) = resolve_worktree_and_branch(base_args)?;

    // Interactive `qtr` starts LIVE by default (no `--execute` needed).
    // Pass `--dry-run` (or type `/dry` / `/exec off`) to switch to offline dry-run.
    let mut live = !base_args.dry_run;
    let mut prefs = EnginePreferences::load(&state_dir).unwrap_or_default();

    let mut commit_accepted = base_args.commit_accepted || prefs.commit_accepted.unwrap_or(false);
    let mut show_quota = base_args.show_quota || prefs.show_quota.unwrap_or(false);
    let mut qa_gate = base_args.qa_gate || prefs.qa_gate.unwrap_or(false);
    let mut parallel_checks = base_args.parallel_checks || prefs.parallel_checks.unwrap_or(false);
    let mut fail_fast = base_args.fail_fast || prefs.fail_fast.unwrap_or(false);
    let mut approval_policy = parse_approval_policy(prefs.approval_policy.as_deref());
    let mut session_access = prefs.session_access.unwrap_or(SessionAccess::ReadOnly);
    let mut skill_mode = SkillRoutingMode::parse_opt(prefs.skill_mode.as_deref());
    let mut default_rounds: u32 = prefs
        .default_rounds
        .unwrap_or(3)
        .clamp(1, MAX_DEBATE_ROUNDS);
    let mut subagent_timeout_secs: u64 = prefs
        .subagent_timeout_secs
        .unwrap_or(DEFAULT_SUBAGENT_TIMEOUT_SECS)
        .clamp(30, 900);
    let mut max_parallel_subagents: usize = prefs
        .max_parallel_subagents
        .unwrap_or(DEFAULT_MAX_PARALLEL_SUBAGENTS)
        .clamp(1, MAX_SUBAGENTS);

    let mut codex_cfg = CodexConfig::default();
    if let Some(ref b) = base_args.codex_bin {
        codex_cfg.bin = b.clone();
    }
    if let Some(ref m) = base_args.codex_model {
        codex_cfg.model = m.clone();
    }

    let mut agy_lead_cfg = AgyLeadConfig::default();
    if let Some(ref b) = base_args.agy_bin {
        agy_lead_cfg.bin = b.clone();
    }

    let mut agy_cfg = AgyConfig::default();
    if let Some(ref b) = base_args.agy_bin {
        agy_cfg.bin = b.clone();
    }
    if let Some(ref m) = base_args.agy_model {
        agy_cfg.model = m.clone();
    }
    if let Some(ref m) = base_args.dev_model {
        agy_cfg.model = m.clone();
    }

    let mut claude_cfg = GenericCliConfig::claude_default();
    if let Some(ref b) = base_args.claude_bin {
        claude_cfg.bin = b.clone();
    }
    let mut gemini_cfg = GenericCliConfig::gemini_default();
    if let Some(ref b) = base_args.gemini_bin {
        gemini_cfg.bin = b.clone();
    }

    if let Some(ref m) = prefs.dev_model
        && base_args.agy_model.is_none()
        && base_args.dev_model.is_none()
    {
        agy_cfg.model = m.clone();
    }
    if let Some(ref e) = prefs.dev_effort {
        agy_cfg.effort = e.clone();
    }

    // Run all local AI CLI `--version` probes AND (on TTY) `agy models` discovery in parallel
    // while showing an instant startup spinner (zero model inference).
    boot_spinner.set_stage("probing installed AI CLIs & models…");
    let want_models = io::stdin().is_terminal();
    let (detected_clis, discovered_agy_models) = std::thread::scope(|s| {
        let cli_handle = s.spawn(|| {
            discover_installed_clis(
                &codex_cfg.bin,
                &agy_cfg.bin,
                &claude_cfg.bin,
                &gemini_cfg.bin,
            )
        });
        let models_handle = s.spawn(|| {
            if want_models {
                fetch_agy_models(&agy_cfg.bin, &worktree, Duration::from_secs(4))
            } else {
                Vec::new()
            }
        });
        let clis = cli_handle.join().unwrap_or_default();
        let models = models_handle.join().unwrap_or_default();
        (clis, models)
    });
    boot_spinner.finish();

    let codex_probe = detected_clis
        .iter()
        .find(|c| c.kind == CliKind::Codex)
        .map(DetectedCli::to_cli_probe)
        .unwrap_or(crate::process::CliProbe {
            available: false,
            version: None,
            detail: Some("missing".to_string()),
        });
    let agy_probe = detected_clis
        .iter()
        .find(|c| c.kind == CliKind::Agy)
        .map(DetectedCli::to_cli_probe)
        .unwrap_or(crate::process::CliProbe {
            available: false,
            version: None,
            detail: Some("missing".to_string()),
        });
    let cli_line = format_detected_cli_line(&codex_probe, &agy_probe, &detected_clis);

    let mut lead_provider = if let Some(ref lp) = base_args.lead_provider {
        LeadProvider::parse_str(lp)?
    } else {
        prefs.lead_provider.unwrap_or(LeadProvider::Codex)
    };
    let mut dev_provider = if let Some(ref dp) = base_args.dev_provider {
        DevProvider::parse_str(dp)?
    } else {
        prefs.dev_provider.unwrap_or(DevProvider::Agy)
    };

    // Resolve engine mode (CLI flag > saved preference > first-run TTY discovery picker > smart auto).
    let mut engine_mode = if let Some(ref raw) = base_args.engine {
        let m = EngineMode::parse_str(raw)?;
        if m == EngineMode::AgySolo {
            lead_provider = LeadProvider::Agy;
            dev_provider = DevProvider::Agy;
        }
        m
    } else if base_args.no_codex {
        EngineMode::NoCodex
    } else if let Some(saved) = prefs.mode {
        if saved == EngineMode::Dual
            && lead_provider == LeadProvider::Codex
            && !codex_probe.available
            && agy_probe.available
        {
            if io::stdin().is_terminal() {
                let (m, lp, dp) = pick_engine_interactively(
                    &codex_probe,
                    &agy_probe,
                    &detected_clis,
                    &state_dir,
                    &mut prefs,
                    ui,
                );
                lead_provider = lp;
                dev_provider = dp;
                m
            } else {
                println!(
                    "  {} {}",
                    ui.amber("ENGINE"),
                    ui.muted("codex not found; auto-switching to agy-solo (use /engine to change)")
                );
                lead_provider = LeadProvider::Agy;
                dev_provider = DevProvider::Agy;
                EngineMode::AgySolo
            }
        } else {
            if saved == EngineMode::AgySolo {
                lead_provider = LeadProvider::Agy;
                dev_provider = DevProvider::Agy;
            }
            saved
        }
    } else if !codex_probe.available && agy_probe.available {
        if io::stdin().is_terminal() {
            let (m, lp, dp) = pick_engine_interactively(
                &codex_probe,
                &agy_probe,
                &detected_clis,
                &state_dir,
                &mut prefs,
                ui,
            );
            lead_provider = lp;
            dev_provider = dp;
            m
        } else {
            println!(
                "  {} {}",
                ui.amber("ENGINE"),
                ui.muted("codex not found; auto-selected agy-solo (use /engine to switch)")
            );
            lead_provider = LeadProvider::Agy;
            dev_provider = DevProvider::Agy;
            EngineMode::AgySolo
        }
    } else if io::stdin().is_terminal() && codex_probe.available && agy_probe.available {
        let (m, lp, dp) = pick_engine_interactively(
            &codex_probe,
            &agy_probe,
            &detected_clis,
            &state_dir,
            &mut prefs,
            ui,
        );
        lead_provider = lp;
        dev_provider = dp;
        m
    } else {
        EngineMode::Dual
    };

    if let Some(ref lm) = base_args.lead_model {
        match engine_mode {
            EngineMode::AgySolo => agy_lead_cfg.model = lm.clone(),
            _ => codex_cfg.model = lm.clone(),
        }
    } else if let Some(lm) = saved_lead_model_for(&prefs, engine_mode) {
        match engine_mode {
            EngineMode::AgySolo => agy_lead_cfg.model = lm,
            _ => codex_cfg.model = lm,
        }
    }
    if let Some(ref le) = base_args.lead_effort {
        match engine_mode {
            EngineMode::AgySolo => agy_lead_cfg.effort = le.clone(),
            _ => codex_cfg.reasoning_effort = le.clone(),
        }
    } else if let Some(ref le) = prefs.lead_effort {
        match engine_mode {
            EngineMode::AgySolo => agy_lead_cfg.effort = le.clone(),
            _ => codex_cfg.reasoning_effort = le.clone(),
        }
    }

    let mut active_skill: Option<SkillPack> = match base_args.skill {
        Some(ref name) => Some(find_skill(&worktree, name)?),
        None => prefs
            .active_skill
            .as_deref()
            .and_then(|name| find_skill(&worktree, name).ok()),
    };

    let mode_label = if live {
        "INTERACTIVE · LIVE"
    } else {
        "INTERACTIVE · DRY"
    };
    let tone = if live { Tone::Ok } else { Tone::Warn };

    let mut repo_memory = RepoMemory::load(&state_dir);
    let memory_summary = if repo_memory.is_empty() {
        format!(
            "fresh · auto-saved per repo (BM25 cap ~{} tok · /memory · /reset)",
            RepoMemory::approx_prompt_tokens()
        )
    } else {
        format!(
            "restored {} turn(s) · {} digest item(s)  (BM25 cap ~{} tok · /memory · /reset)",
            repo_memory.turn_count(),
            repo_memory.digest_count(),
            RepoMemory::approx_prompt_tokens()
        )
    };

    let engine_label = engine_pill_label(engine_mode, lead_provider, dev_provider);
    ui.startup_hero_card(
        mode_label,
        tone,
        &engine_label,
        &[
            (
                "Repo",
                format!("{}  (branch {})", worktree.display(), branch),
            ),
            ("Engine", format!("{engine_label}  ·  {cli_line}")),
            (
                "Models",
                models_summary(
                    engine_mode,
                    lead_provider,
                    dev_provider,
                    &codex_cfg,
                    &agy_lead_cfg,
                    &agy_cfg,
                    &claude_cfg,
                    &gemini_cfg,
                ),
            ),
            ("Memory", memory_summary),
            (
                "Controls",
                format!(
                    "access={} · rounds={} · parallel={} · timeout={}s · commit={} · quota={} · qa={}",
                    session_access.as_str(),
                    default_rounds,
                    max_parallel_subagents,
                    subagent_timeout_secs,
                    on_off(commit_accepted),
                    on_off(show_quota),
                    on_off(qa_gate)
                ),
            ),
        ],
    );
    if session_access != SessionAccess::ReadOnly {
        println!(
            "  {} {}",
            ui.amber("ACCESS"),
            ui.muted(&format!(
                "Session access is '{}' (--sandbox ON). Run `/access read-only` anytime to lock back.",
                session_access.as_str()
            ))
        );
    }
    if engine_mode == EngineMode::Dual
        && lead_provider == LeadProvider::Codex
        && !codex_probe.available
    {
        println!(
            "  {} {}",
            ui.amber("!"),
            ui.muted(
                "Codex CLI missing. Run `/engine agy-solo` or `/engine claude+agy` to switch providers."
            )
        );
    }
    if dev_provider == DevProvider::Agy && !agy_probe.available {
        println!(
            "  {} {}",
            ui.amber("!"),
            ui.muted(&format!(
                "AGY CLI '{}' not found ({}). Install `agy` before live coding or sub-agent debates.",
                agy_cfg.bin,
                agy_probe.detail.as_deref().unwrap_or("missing")
            ))
        );
    }

    let mut update_handle: Option<
        std::thread::JoinHandle<Option<crate::update::UpdateCheckResult>>,
    > = None;
    if live
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && !crate::update::update_check_disabled()
        && let Some(cache_dir) = crate::update::default_cache_dir()
    {
        if let Some(cached) = crate::update::check_cached_only(&cache_dir) {
            crate::update::print_update_banner(&cached, ui);
        } else {
            update_handle = Some(std::thread::spawn(move || {
                crate::update::check_background_cached(&cache_dir)
            }));
        }
    }

    ui.command_bar();
    if !live {
        println!(
            "  {} {}",
            ui.amber("DRY RUN"),
            ui.muted("Started with --dry-run. Type /exec on for live chat & debates (or /config).")
        );
    }
    println!();

    let mut input_history: Vec<String> = Vec::new();
    let mut verify_snapshot: Option<String> = None;
    let mut service_mgr = ServiceManager::new(&worktree, &state_dir);

    loop {
        if update_handle.as_ref().is_some_and(|h| h.is_finished())
            && let Some(handle) = update_handle.take()
            && let Ok(Some(res)) = handle.join()
        {
            crate::update::print_update_banner(&res, ui);
        }
        // Dynamically adapt UI width if the user resized their terminal window mid-session.
        ui.refresh_width();
        let base_pill = engine_pill_label(engine_mode, lead_provider, dev_provider);
        let active_svcs = service_mgr.active_count();
        let mut pill_parts = vec![base_pill];
        match session_access {
            SessionAccess::ReadOnly => {}
            SessionAccess::Edit => pill_parts.push("edit".to_string()),
            SessionAccess::Auto => pill_parts.push("auto".to_string()),
            SessionAccess::Full => pill_parts.push("FULL".to_string()),
        }
        if active_svcs > 0 {
            pill_parts.push(format!("{active_svcs} srv"));
        }
        let eng_pill = pill_parts.join(" · ");
        let prompt_str = ui.prompt_prefix_with_context(
            live,
            &eng_pill,
            active_skill.as_ref().map(|s| s.id.as_str()),
        );
        let hint_ctx = build_hint_context(
            &worktree,
            engine_mode,
            &codex_cfg,
            &agy_lead_cfg,
            &agy_cfg,
            &discovered_agy_models,
        );
        let line = match read_line_with_hints(&prompt_str, &hint_ctx, &input_history, ui)? {
            LineInput::Line(s) => s,
            LineInput::Eof => break,
            LineInput::Interrupted => {
                println!("  {}", ui.muted("(input cancelled — type /quit to exit)"));
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if input_history.last().map(String::as_str) != Some(trimmed) {
            input_history.push(trimmed.to_string());
            if input_history.len() > 100 {
                input_history.remove(0);
            }
        }
        // Reset Ctrl+C flag before each new interactive command so the shell stays usable.
        clear_interrupted();

        if let Some(rest) = trimmed.strip_prefix('/') {
            let mut parts = rest.split_whitespace();
            let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
            let arg_rest = rest.trim_start_matches(|c: char| !c.is_whitespace()).trim();

            match cmd.as_str() {
                "quit" | "exit" | "q" => {
                    let stopped = service_mgr.stop_all();
                    if !stopped.is_empty() {
                        ui.step_rust(
                            "DEV",
                            &format!(
                                "stopped {} background service(s): {}",
                                stopped.len(),
                                stopped.join(", ")
                            ),
                            true,
                        );
                    }
                    if !repo_memory.is_empty() {
                        println!(
                            "  {} {}",
                            ui.muted("Memory saved:"),
                            ui.dim(&format!(
                                "{} turn(s) persisted for this repo — restored next time you run qtr (use /reset to forget).",
                                repo_memory.turn_count()
                            ))
                        );
                    }
                    println!(
                        "  {} {}",
                        ui.muted("Goodbye."),
                        ui.dim(&format!("— {} Relay", ui.brand_wordmark()))
                    );
                    break;
                }
                "help" | "h" | "?" => {
                    if arg_rest.is_empty() {
                        print_help(ui);
                    } else {
                        print_command_guide(arg_rest, ui);
                    }
                }
                "memory" | "mem" => {
                    handle_memory_command(&mut repo_memory, &state_dir, arg_rest, ui);
                }
                "dev" | "serve" | "servers" => {
                    handle_dev_command(
                        &mut service_mgr,
                        &mut repo_memory,
                        &state_dir,
                        arg_rest,
                        session_access.is_lead_delegated(),
                        ui,
                    );
                }
                "access" | "permissions" => {
                    handle_access_command(
                        &mut session_access,
                        &mut prefs,
                        &state_dir,
                        arg_rest,
                        false,
                        ui,
                    );
                }
                "readonly" | "ro" => {
                    handle_access_command(
                        &mut session_access,
                        &mut prefs,
                        &state_dir,
                        arg_rest,
                        true,
                        ui,
                    );
                }
                "reset" => {
                    handle_memory_reset(&mut repo_memory, &state_dir, arg_rest, ui);
                }
                "engine" => {
                    if arg_rest.is_empty() {
                        let (m, lp, dp) = pick_engine_interactively(
                            &codex_probe,
                            &agy_probe,
                            &detected_clis,
                            &state_dir,
                            &mut prefs,
                            ui,
                        );
                        engine_mode = m;
                        lead_provider = lp;
                        dev_provider = dp;
                    } else if let Some((l_raw, d_raw)) = arg_rest.split_once('+') {
                        match (
                            LeadProvider::parse_str(l_raw),
                            DevProvider::parse_str(d_raw),
                        ) {
                            (Ok(lp), Ok(dp)) => {
                                engine_mode = if lp == LeadProvider::Agy && dp == DevProvider::Agy {
                                    EngineMode::AgySolo
                                } else {
                                    EngineMode::Dual
                                };
                                lead_provider = lp;
                                dev_provider = dp;
                                prefs.mode = Some(engine_mode);
                                prefs.lead_provider = Some(lp);
                                prefs.dev_provider = Some(dp);
                                let _ = prefs.save(&state_dir);
                                ui.step_rust(
                                    "ENGINE",
                                    &format!(
                                        "mode={} (Lead={} · Dev={}, saved)",
                                        engine_pill_label(engine_mode, lead_provider, dev_provider),
                                        lp.as_str(),
                                        dp.as_str()
                                    ),
                                    true,
                                );
                            }
                            (Err(e), _) | (_, Err(e)) => println!("  {} {}", ui.red("✕"), e),
                        }
                    } else {
                        match EngineMode::parse_str(arg_rest) {
                            Ok(m) => {
                                if m == EngineMode::Dual && io::stdin().is_terminal() {
                                    let (lp, dp) = pick_dual_providers_interactively(
                                        &detected_clis,
                                        lead_provider,
                                        dev_provider,
                                        ui,
                                    );
                                    lead_provider = lp;
                                    dev_provider = dp;
                                } else if m == EngineMode::AgySolo {
                                    lead_provider = LeadProvider::Agy;
                                    dev_provider = DevProvider::Agy;
                                } else if m == EngineMode::Dual && !codex_probe.available {
                                    println!(
                                        "  {} {}",
                                        ui.amber("!"),
                                        ui.muted("`codex` CLI was not detected; switching anyway (use /engine agy-solo or /engine claude+agy).")
                                    );
                                }
                                engine_mode = m;
                                prefs.mode = Some(m);
                                prefs.lead_provider = Some(lead_provider);
                                prefs.dev_provider = Some(dev_provider);
                                let _ = prefs.save(&state_dir);
                                ui.step_rust(
                                    "ENGINE",
                                    &format!(
                                        "mode={} (Lead={} · Dev={})",
                                        engine_pill_label(engine_mode, lead_provider, dev_provider),
                                        lead_provider.as_str(),
                                        dev_provider.as_str()
                                    ),
                                    true,
                                );
                            }
                            Err(e) => println!("  {} {}", ui.red("✕"), e),
                        }
                    }
                }
                "verify" | "test" | "checks" => {
                    if matches!(arg_rest, "clear" | "off" | "reset") {
                        verify_snapshot = None;
                        ui.step_rust(
                            "VERIFY",
                            "cleared cached verification snapshot from session context",
                            true,
                        );
                    } else {
                        let auto_run = matches!(arg_rest, "run" | "yes" | "y" | "now");
                        let cfg_path = find_session_config(base_args, &worktree, &state_dir);
                        if let Some(snap) =
                            run_interactive_verify(&worktree, cfg_path.as_deref(), auto_run, ui)
                        {
                            repo_memory.record_and_save(
                                &state_dir,
                                "QTR-VERIFY",
                                MemoryKind::Verify,
                                &snap,
                            );
                            verify_snapshot = Some(snap);
                            ui.step_rust(
                                "VERIFY",
                                "snapshot attached & saved to repo memory — Lead & /discuss sub-agents will now see these real test results",
                                true,
                            );
                        }
                    }
                }
                "lead-model" => {
                    let mut mp = arg_rest.split_whitespace();
                    if let Some(m) = mp.next() {
                        let eff = mp.next();
                        apply_lead_model(
                            engine_mode,
                            &mut codex_cfg,
                            &mut agy_lead_cfg,
                            &mut prefs,
                            &state_dir,
                            m,
                            eff,
                        );
                        ui.step_rust(
                            "LEAD MODEL",
                            &models_summary(
                                engine_mode,
                                lead_provider,
                                dev_provider,
                                &codex_cfg,
                                &agy_lead_cfg,
                                &agy_cfg,
                                &claude_cfg,
                                &gemini_cfg,
                            ),
                            true,
                        );
                    } else if io::stdin().is_terminal() {
                        let choices = lead_model_choices(
                            engine_mode,
                            &codex_cfg,
                            &agy_lead_cfg,
                            &discovered_agy_models,
                        );
                        let current = match engine_mode {
                            EngineMode::AgySolo => agy_lead_cfg.model.as_str(),
                            _ => codex_cfg.model.as_str(),
                        };
                        if let Some(chosen) =
                            pick_model_interactively("SELECT LEAD MODEL", current, &choices, ui)
                        {
                            apply_lead_model(
                                engine_mode,
                                &mut codex_cfg,
                                &mut agy_lead_cfg,
                                &mut prefs,
                                &state_dir,
                                &chosen,
                                None,
                            );
                            ui.step_rust(
                                "LEAD MODEL",
                                &models_summary(
                                    engine_mode,
                                    lead_provider,
                                    dev_provider,
                                    &codex_cfg,
                                    &agy_lead_cfg,
                                    &agy_cfg,
                                    &claude_cfg,
                                    &gemini_cfg,
                                ),
                                true,
                            );
                        }
                    } else {
                        println!(
                            "  {} {}  (usage: /lead-model <model> [effort])",
                            ui.muted("lead:"),
                            models_summary(
                                engine_mode,
                                lead_provider,
                                dev_provider,
                                &codex_cfg,
                                &agy_lead_cfg,
                                &agy_cfg,
                                &claude_cfg,
                                &gemini_cfg,
                            )
                        );
                    }
                }
                "dev-model" => {
                    let mut mp = arg_rest.split_whitespace();
                    if let Some(m) = mp.next() {
                        apply_dev_model(&mut agy_cfg, &mut prefs, &state_dir, m, mp.next());
                        ui.step_rust(
                            "DEV MODEL",
                            &format!("AGY-Dev={} ({})", agy_cfg.model, agy_cfg.effort),
                            true,
                        );
                    } else if io::stdin().is_terminal() {
                        let choices = dev_model_choices(&agy_cfg, &discovered_agy_models);
                        if let Some(chosen) = pick_model_interactively(
                            "SELECT AGY DEV MODEL",
                            &agy_cfg.model,
                            &choices,
                            ui,
                        ) {
                            apply_dev_model(&mut agy_cfg, &mut prefs, &state_dir, &chosen, None);
                            ui.step_rust(
                                "DEV MODEL",
                                &format!("AGY-Dev={} ({})", agy_cfg.model, agy_cfg.effort),
                                true,
                            );
                        }
                    } else {
                        println!(
                            "  {} AGY-Dev={} ({})  (usage: /dev-model <model> [effort])",
                            ui.muted("dev:"),
                            agy_cfg.model,
                            agy_cfg.effort
                        );
                    }
                }
                "lead-effort" => {
                    if !arg_rest.is_empty() {
                        if let Some(valid) = parse_lead_effort(arg_rest) {
                            match engine_mode {
                                EngineMode::AgySolo => agy_lead_cfg.effort = valid.to_string(),
                                _ => codex_cfg.reasoning_effort = valid.to_string(),
                            }
                            prefs.lead_effort = Some(valid.to_string());
                            let _ = prefs.save(&state_dir);
                            ui.step_rust("LEAD EFFORT", &format!("set to '{valid}' (saved)"), true);
                        } else {
                            println!(
                                "  {} valid values: none | low | medium | high | xhigh | max",
                                ui.amber("!")
                            );
                        }
                    } else if io::stdin().is_terminal() {
                        let current = match engine_mode {
                            EngineMode::AgySolo => agy_lead_cfg.effort.as_str(),
                            _ => codex_cfg.reasoning_effort.as_str(),
                        };
                        if let Some(eff) = pick_effort_interactively(
                            "SELECT LEAD EFFORT",
                            current,
                            &["none", "low", "medium", "high", "xhigh", "max"],
                            ui,
                        ) {
                            match engine_mode {
                                EngineMode::AgySolo => agy_lead_cfg.effort = eff.clone(),
                                _ => codex_cfg.reasoning_effort = eff.clone(),
                            }
                            prefs.lead_effort = Some(eff.clone());
                            let _ = prefs.save(&state_dir);
                            ui.step_rust("LEAD EFFORT", &format!("set to '{eff}' (saved)"), true);
                        }
                    } else {
                        println!(
                            "  {} usage: /lead-effort none|low|medium|high|xhigh|max",
                            ui.muted("lead-effort:")
                        );
                    }
                }
                "dev-effort" => {
                    if !arg_rest.is_empty() {
                        if let Some(valid) = parse_dev_effort(arg_rest) {
                            agy_cfg.effort = valid.to_string();
                            prefs.dev_effort = Some(valid.to_string());
                            let _ = prefs.save(&state_dir);
                            ui.step_rust("DEV EFFORT", &format!("set to '{valid}' (saved)"), true);
                        } else {
                            println!(
                                "  {} valid values: none | low | medium | high | xhigh | max",
                                ui.amber("!")
                            );
                        }
                    } else if io::stdin().is_terminal() {
                        if let Some(eff) = pick_effort_interactively(
                            "SELECT AGY DEV EFFORT",
                            &agy_cfg.effort,
                            &["none", "low", "medium", "high", "xhigh", "max"],
                            ui,
                        ) {
                            agy_cfg.effort = eff.clone();
                            prefs.dev_effort = Some(eff.clone());
                            let _ = prefs.save(&state_dir);
                            ui.step_rust("DEV EFFORT", &format!("set to '{eff}' (saved)"), true);
                        }
                    } else {
                        println!(
                            "  {} dev={}  (usage: /dev-effort none|low|medium|high|xhigh|max)",
                            ui.muted("dev-effort:"),
                            agy_cfg.effort
                        );
                    }
                }
                "model" | "models" => {
                    let mut m_parts = arg_rest.split_whitespace();
                    if let Some(lm) = m_parts.next() {
                        apply_lead_model(
                            engine_mode,
                            &mut codex_cfg,
                            &mut agy_lead_cfg,
                            &mut prefs,
                            &state_dir,
                            lm,
                            None,
                        );
                        if let Some(am) = m_parts.next() {
                            apply_dev_model(&mut agy_cfg, &mut prefs, &state_dir, am, None);
                        }
                        ui.step_rust(
                            "MODELS",
                            &models_summary(
                                engine_mode,
                                lead_provider,
                                dev_provider,
                                &codex_cfg,
                                &agy_lead_cfg,
                                &agy_cfg,
                                &claude_cfg,
                                &gemini_cfg,
                            ),
                            true,
                        );
                    } else if io::stdin().is_terminal() {
                        run_model_menu(
                            engine_mode,
                            &mut codex_cfg,
                            &mut agy_lead_cfg,
                            &mut agy_cfg,
                            &discovered_agy_models,
                            &mut prefs,
                            &state_dir,
                            ui,
                        );
                    } else {
                        println!(
                            "  {} {}  (usage: /model <lead_model> [dev_model])",
                            ui.muted("models:"),
                            models_summary(
                                engine_mode,
                                lead_provider,
                                dev_provider,
                                &codex_cfg,
                                &agy_lead_cfg,
                                &agy_cfg,
                                &claude_cfg,
                                &gemini_cfg,
                            )
                        );
                    }
                }
                "config" | "setup" | "customize" | "settings" => {
                    if arg_rest == "reset" {
                        let _ = EnginePreferences::clear(&state_dir);
                        prefs = EnginePreferences::default();
                        if engine_mode == EngineMode::AgySolo {
                            lead_provider = LeadProvider::Agy;
                            dev_provider = DevProvider::Agy;
                        } else {
                            lead_provider = LeadProvider::Codex;
                            dev_provider = DevProvider::Agy;
                        }
                        codex_cfg.model = CodexConfig::default().model;
                        codex_cfg.reasoning_effort = CodexConfig::default().reasoning_effort;
                        agy_lead_cfg.model = AgyLeadConfig::default().model;
                        agy_lead_cfg.effort = AgyLeadConfig::default().effort;
                        agy_cfg.model = AgyConfig::default().model;
                        agy_cfg.effort = AgyConfig::default().effort;
                        default_rounds = 3;
                        subagent_timeout_secs = DEFAULT_SUBAGENT_TIMEOUT_SECS;
                        max_parallel_subagents = DEFAULT_MAX_PARALLEL_SUBAGENTS;
                        approval_policy = ApprovalPolicy::Ask;
                        session_access = SessionAccess::ReadOnly;
                        commit_accepted = false;
                        show_quota = false;
                        qa_gate = false;
                        parallel_checks = false;
                        fail_fast = false;
                        active_skill = None;
                        ui.step_rust(
                            "CONFIG",
                            "saved preferences cleared & defaults restored",
                            true,
                        );
                    } else if io::stdin().is_terminal() {
                        run_config_menu(
                            &worktree,
                            &state_dir,
                            &codex_probe,
                            &agy_probe,
                            &detected_clis,
                            &discovered_agy_models,
                            &mut engine_mode,
                            &mut lead_provider,
                            &mut dev_provider,
                            &mut codex_cfg,
                            &mut agy_lead_cfg,
                            &mut agy_cfg,
                            &mut active_skill,
                            &mut default_rounds,
                            &mut subagent_timeout_secs,
                            &mut max_parallel_subagents,
                            &mut approval_policy,
                            &mut session_access,
                            &mut commit_accepted,
                            &mut show_quota,
                            &mut qa_gate,
                            &mut parallel_checks,
                            &mut fail_fast,
                            &mut live,
                            &mut prefs,
                            ui,
                        );
                    } else {
                        print_config_summary(
                            engine_mode,
                            lead_provider,
                            dev_provider,
                            &codex_cfg,
                            &agy_lead_cfg,
                            &agy_cfg,
                            active_skill.as_ref(),
                            default_rounds,
                            subagent_timeout_secs,
                            max_parallel_subagents,
                            approval_policy,
                            session_access,
                            commit_accepted,
                            show_quota,
                            qa_gate,
                            parallel_checks,
                            fail_fast,
                            live,
                            ui,
                        );
                    }
                }
                "skills" => {
                    handle_skills_dashboard(
                        &worktree,
                        &state_dir,
                        &mut prefs,
                        &mut active_skill,
                        &mut skill_mode,
                        ui,
                    );
                }
                "skill" => {
                    handle_skill_command(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                        live,
                        default_rounds,
                        subagent_timeout_secs,
                        max_parallel_subagents,
                        approval_policy,
                        session_access,
                        verify_snapshot.as_deref(),
                        &mut prefs,
                        &mut active_skill,
                        &mut skill_mode,
                        &mut repo_memory,
                        arg_rest,
                        ui,
                    );
                }
                "doctor" => {
                    let mut a = session_args(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    );
                    a.command = Command::Doctor;
                    a.execute = live || arg_rest == "live" || arg_rest == "--execute";
                    if let Err(e) = run_doctor(&a, ui) {
                        println!("  {} {}", ui.red("✕"), e);
                    }
                }
                "diff" => {
                    let target = if !arg_rest.is_empty() {
                        arg_rest.to_string()
                    } else {
                        find_latest_checkpoint(&state_dir)
                            .and_then(|p| crate::state::Checkpoint::load(&p).ok())
                            .map(|cp| cp.starting_head)
                            .unwrap_or_else(|| "HEAD".to_string())
                    };
                    match git::diff_stat_since(&worktree, &target) {
                        Ok(stat) => {
                            let commits = git::log_oneline_since(&worktree, Some(&target), 15)
                                .unwrap_or_default();
                            println!(
                                "\n  {} base={}",
                                ui.bold("DIFF"),
                                ui.muted(short_sha(&target))
                            );
                            for c in commits {
                                println!("  {} {}", ui.agy("●"), ui.muted(&c));
                            }
                            if stat.trim().is_empty() {
                                println!("  {}", ui.muted("(no tracked diff)"));
                            } else {
                                for l in stat.lines() {
                                    println!("  {}", ui.fg(l));
                                }
                            }
                        }
                        Err(e) => println!("  {} {}", ui.red("✕"), e),
                    }
                }
                "undo" | "rollback" => {
                    let mut up = arg_rest.split_whitespace();
                    let target = up
                        .next()
                        .filter(|s| *s != "execute")
                        .map(ToString::to_string)
                        .or_else(|| {
                            find_latest_checkpoint(&state_dir)
                                .and_then(|p| crate::state::Checkpoint::load(&p).ok())
                                .map(|cp| cp.starting_head)
                        })
                        .unwrap_or_else(|| "HEAD".to_string());
                    let do_exec = arg_rest
                        .split_whitespace()
                        .any(|t| t == "execute" || t == "--execute");
                    match git::rollback_safe(&worktree, &target, do_exec) {
                        Ok(plan) => {
                            ui.step_rust(
                                if plan.executed {
                                    "ROLLBACK"
                                } else {
                                    "ROLLBACK (DRY)"
                                },
                                &format!(
                                    "ref={} commits={} dirty={} untracked_preserved={}{}",
                                    short_sha(&plan.target_ref),
                                    plan.commits_to_revert.len(),
                                    plan.tracked_dirty.len(),
                                    plan.untracked_preserved.len(),
                                    plan.backup_branch
                                        .as_deref()
                                        .map(|b| format!(" backup={b}"))
                                        .unwrap_or_default()
                                ),
                                true,
                            );
                            if !plan.executed {
                                println!(
                                    "  {}",
                                    ui.muted("Run `/undo <ref> execute` to apply safe revert (backup branch created first).")
                                );
                            }
                        }
                        Err(e) => println!("  {} {}", ui.red("✕"), e),
                    }
                }
                "report" => {
                    let mut a = session_args(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    );
                    a.command = Command::Report;
                    if !arg_rest.is_empty() {
                        a.out_file = Some(PathBuf::from(arg_rest));
                    }
                    if let Err(e) = run_report(&a, ui) {
                        println!("  {} {}", ui.red("✕"), e);
                    }
                }
                "update" | "version" => {
                    let _ = crate::update::run_update_command(base_args, ui);
                }
                "limit" | "limits" | "quota" => {
                    let mut a = session_args(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    );
                    a.command = Command::Limits;
                    a.execute = live || arg_rest == "live" || arg_rest == "--execute";
                    if !a.execute {
                        println!(
                            "  {} {}",
                            ui.muted("tip:"),
                            ui.muted("Run /limit live (or /exec on) to query live `agy usage`.")
                        );
                    }
                    if let Err(e) = run_limits(&a, ui) {
                        println!("  {} {}", ui.red("✕"), e);
                    }
                }
                "status" | "st" => {
                    let mut a = session_args(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    );
                    a.command = Command::Status;
                    if let Err(e) = run_status(&a, ui) {
                        println!("  {} {}", ui.muted("info:"), e.message);
                    }
                }
                "roadmap" | "rm" => {
                    let cfg_path = find_session_config(base_args, &worktree, &state_dir);
                    match cfg_path {
                        Some(p) => match Config::load(&p) {
                            Ok(cfg) => ui.print_config_roadmap(&cfg),
                            Err(e) => println!("  {} {}", ui.red("✕"), e),
                        },
                        None => println!(
                            "  {}",
                            ui.muted("No roadmap yet. Chat with Lead, or run /plan or /init.")
                        ),
                    }
                }
                "init" => {
                    let mut a = session_args(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    );
                    a.command = Command::Init;
                    if let Err(e) = run_init(&a, ui) {
                        println!("  {} {}", ui.red("✕"), e);
                    }
                }
                "dry" => {
                    live = false;
                    ui.step_rust("MODE", "switched to DRY RUN (no model calls)", true);
                }
                "exec" => match arg_rest {
                    "on" | "live" | "true" => {
                        live = true;
                        ui.step_rust("MODE", "switched to LIVE execution (real CLI calls)", true);
                    }
                    "off" | "dry" | "false" => {
                        live = false;
                        ui.step_rust("MODE", "switched to DRY RUN (no model calls)", true);
                    }
                    _ => {
                        live = !live;
                        ui.step_rust(
                            "MODE",
                            &format!(
                                "live execution is now {}",
                                if live { "ON" } else { "OFF (dry-run)" }
                            ),
                            true,
                        );
                    }
                },
                "commit" => {
                    commit_accepted = toggle_flag(arg_rest, commit_accepted);
                    prefs.commit_accepted = Some(commit_accepted);
                    let _ = prefs.save(&state_dir);
                    ui.step_rust(
                        "COMMIT",
                        &format!(
                            "local commit on ACCEPT is now {} (no push, saved)",
                            on_off(commit_accepted)
                        ),
                        true,
                    );
                }
                "show-quota" | "autoquota" => {
                    show_quota = toggle_flag(arg_rest, show_quota);
                    prefs.show_quota = Some(show_quota);
                    let _ = prefs.save(&state_dir);
                    ui.step_rust(
                        "QUOTA",
                        &format!(
                            "auto-query `agy usage` on /run is now {} (saved)",
                            on_off(show_quota)
                        ),
                        true,
                    );
                }
                "qa-gate" => {
                    qa_gate = toggle_flag(arg_rest, qa_gate);
                    prefs.qa_gate = Some(qa_gate);
                    let _ = prefs.save(&state_dir);
                    ui.step_rust(
                        "QA GATE",
                        &format!(
                            "isolated read-only AGY QA gate is now {} (saved)",
                            on_off(qa_gate)
                        ),
                        true,
                    );
                }
                "parallel" | "parallel-checks" => {
                    parallel_checks = toggle_flag(arg_rest, parallel_checks);
                    prefs.parallel_checks = Some(parallel_checks);
                    let _ = prefs.save(&state_dir);
                    ui.step_rust(
                        "PARALLEL",
                        &format!(
                            "parallel read-only checks are now {} (saved)",
                            on_off(parallel_checks)
                        ),
                        true,
                    );
                }
                "fail-fast" => {
                    fail_fast = toggle_flag(arg_rest, fail_fast);
                    prefs.fail_fast = Some(fail_fast);
                    let _ = prefs.save(&state_dir);
                    ui.step_rust(
                        "FAIL-FAST",
                        &format!(
                            "fail-fast check cancel is now {} (saved)",
                            on_off(fail_fast)
                        ),
                        true,
                    );
                }
                "approvals" | "approval" => match arg_rest {
                    "codex" | "lead" => {
                        approval_policy = ApprovalPolicy::Codex;
                        prefs.approval_policy = Some("codex".to_string());
                        let _ = prefs.save(&state_dir);
                        ui.step_rust(
                            "APPROVALS",
                            "Lead may approve bounded retries (--sandbox stays ON; saved)",
                            true,
                        );
                    }
                    "ask" | "owner" => {
                        approval_policy = ApprovalPolicy::Ask;
                        prefs.approval_policy = Some("ask".to_string());
                        let _ = prefs.save(&state_dir);
                        ui.step_rust(
                            "APPROVALS",
                            "Lead approves safe no-tool retries; owner confirms --mode auto --sandbox (saved)",
                            true,
                        );
                    }
                    "deny" | "off" => {
                        approval_policy = ApprovalPolicy::Deny;
                        prefs.approval_policy = Some("deny".to_string());
                        let _ = prefs.save(&state_dir);
                        ui.step_rust(
                            "APPROVALS",
                            "denied actions will never be retried (saved)",
                            true,
                        );
                    }
                    _ => {
                        println!(
                            "  {} approvals={}  (usage: /approvals ask|codex|deny)",
                            ui.muted("policy:"),
                            ui.codex(approval_label(approval_policy))
                        );
                    }
                },
                "rounds" | "round" => {
                    if let Ok(r) = arg_rest.parse::<u32>()
                        && (1..=MAX_DEBATE_ROUNDS).contains(&r)
                    {
                        default_rounds = r;
                        prefs.default_rounds = Some(r);
                        let _ = prefs.save(&state_dir);
                        ui.step_rust(
                            "ROUNDS",
                            &format!(
                                "default multi-round debate cap set to {default_rounds} (max {MAX_DEBATE_ROUNDS}, saved)"
                            ),
                            true,
                        );
                    } else {
                        println!(
                            "  {} rounds={default_rounds}  (usage: /rounds 1..={MAX_DEBATE_ROUNDS})",
                            ui.muted("debate:")
                        );
                    }
                }
                "timeout" => {
                    if let Ok(secs) = arg_rest.parse::<u64>()
                        && (30..=900).contains(&secs)
                    {
                        subagent_timeout_secs = secs;
                        prefs.subagent_timeout_secs = Some(secs);
                        let _ = prefs.save(&state_dir);
                        ui.step_rust(
                            "TIMEOUT",
                            &format!("sub-agent timeout set to {subagent_timeout_secs}s (saved)"),
                            true,
                        );
                    } else {
                        println!(
                            "  {} timeout={subagent_timeout_secs}s  (usage: /timeout 30..=900)",
                            ui.muted("sub-agents:")
                        );
                    }
                }
                "concurrency" | "parallel-agents" => {
                    if let Ok(n) = arg_rest.parse::<usize>()
                        && (1..=MAX_SUBAGENTS).contains(&n)
                    {
                        max_parallel_subagents = n;
                        prefs.max_parallel_subagents = Some(n);
                        let _ = prefs.save(&state_dir);
                        ui.step_rust(
                            "CONCURRENCY",
                            &format!(
                                "max parallel sub-agents per wave set to {max_parallel_subagents} (saved)"
                            ),
                            true,
                        );
                    } else {
                        println!(
                            "  {} max_parallel={max_parallel_subagents}  (usage: /concurrency 1..={MAX_SUBAGENTS})",
                            ui.muted("sub-agents:")
                        );
                    }
                }
                "discuss" => {
                    if !live {
                        println!(
                            "  {} {}",
                            ui.amber("DRY RUN"),
                            ui.muted(
                                "Type /exec on first to launch parallel AGY sub-agent discussion."
                            )
                        );
                    } else if let Some(lead) = build_session_lead(
                        engine_mode,
                        lead_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    ) {
                        let (rounds, topic_owned) = parse_discuss_args(arg_rest, default_rounds);
                        let topic = if topic_owned.is_empty() {
                            "What should we focus on today, and what skills exist and how do they work?"
                        } else {
                            topic_owned.as_str()
                        };
                        let pool = list_enabled_skills(&worktree, &prefs.disabled_skills);
                        let briefs = match active_skill {
                            Some(ref s) => build_skill_briefs(s, topic),
                            None => vec![
                                SubagentBrief {
                                    name: "today-focus".to_string(),
                                    role: "Session planner".to_string(),
                                    task: format!(
                                        "Briefly share what you can help with today on this topic: {topic}"
                                    ),
                                    skill: None,
                                    skill_note: None,
                                },
                                SubagentBrief {
                                    name: "skills-guide".to_string(),
                                    role: "AGY skills specialist".to_string(),
                                    task: "List the AGY skills/tools relevant to you and briefly explain how they work in normal plain text.".to_string(),
                                    skill: None,
                                    skill_note: None,
                                },
                            ],
                        };
                        repo_memory.record_and_save(
                            &state_dir,
                            "Owner",
                            MemoryKind::Chat,
                            &format!("/discuss {topic}"),
                        );
                        run_discussion_flow(
                            &worktree,
                            &state_dir,
                            &lead,
                            &agy_cfg,
                            topic,
                            &briefs,
                            rounds,
                            subagent_timeout_secs,
                            max_parallel_subagents,
                            approval_policy,
                            session_access,
                            &pool,
                            active_skill.as_ref(),
                            skill_mode,
                            verify_snapshot.as_deref(),
                            &mut repo_memory,
                            ui,
                        );
                    } else {
                        println!(
                            "  {} `/discuss` requires `dual` or `agy-solo` engine mode (switch via `/engine agy-solo`).",
                            ui.amber("!")
                        );
                    }
                }
                "plan" => {
                    if !live {
                        println!(
                            "  {} {}",
                            ui.amber("DRY RUN"),
                            ui.muted(
                                "No model call made. Type /exec on first to start live planning."
                            )
                        );
                    } else {
                        let mut a = session_args(
                            base_args,
                            &worktree,
                            &branch,
                            &state_dir,
                            engine_mode,
                            lead_provider,
                            dev_provider,
                            &codex_cfg,
                            &agy_lead_cfg,
                            &agy_cfg,
                            &claude_cfg,
                            &gemini_cfg,
                        );
                        a.command = Command::Plan;
                        a.execute = true;
                        a.skill = active_skill.as_ref().map(|s| s.id.clone());
                        if !arg_rest.is_empty() {
                            a.goal = Some(arg_rest.to_string());
                        }
                        if let Err(e) = run_plan(&a, ui) {
                            println!("  {} {}", ui.red("✕"), e);
                        }
                    }
                }
                "run" => {
                    let mut a = session_args(
                        base_args,
                        &worktree,
                        &branch,
                        &state_dir,
                        engine_mode,
                        lead_provider,
                        dev_provider,
                        &codex_cfg,
                        &agy_lead_cfg,
                        &agy_cfg,
                        &claude_cfg,
                        &gemini_cfg,
                    );
                    a.command = Command::Run;
                    a.execute = live;
                    a.commit_accepted = commit_accepted;
                    a.show_quota = show_quota;
                    a.qa_gate = qa_gate;
                    a.parallel_checks = parallel_checks;
                    a.fail_fast = fail_fast;
                    a.skill = active_skill.as_ref().map(|s| s.id.clone());
                    if let Ok(n) = arg_rest.parse::<u32>()
                        && n >= 1
                    {
                        a.max_milestones = Some(n);
                    }
                    let cfg_path = find_session_config(base_args, &worktree, &state_dir);
                    match cfg_path {
                        Some(p) => {
                            a.config = Some(p.clone());
                            match Config::load(&p) {
                                Ok(mut cfg) => {
                                    apply_overrides(&mut cfg, &a);
                                    if let Err(e) = workflow::run(&a, &cfg, ui) {
                                        println!("  {} {}", ui.red("✕"), e);
                                    }
                                }
                                Err(e) => println!("  {} {}", ui.red("✕"), e),
                            }
                        }
                        None => println!(
                            "  {}",
                            ui.muted("No roadmap found. Chat with Lead or run /plan first.")
                        ),
                    }
                }
                other => {
                    println!(
                        "  {} unknown command '/{other}'. Type {} for commands.",
                        ui.amber("!"),
                        ui.codex("/help")
                    );
                }
            }
        } else if !live {
            println!(
                "  {} {}",
                ui.amber("DRY RUN"),
                ui.muted(&format!(
                    "Did not send \"{trimmed}\" because exec=OFF. Type /exec on to enable live chat."
                ))
            );
        } else if let Some(lead) = build_session_lead(
            engine_mode,
            lead_provider,
            &codex_cfg,
            &agy_lead_cfg,
            &claude_cfg,
            &gemini_cfg,
        ) {
            let lead_name = lead.backend.display_name();
            let pool = list_enabled_skills(&worktree, &prefs.disabled_skills);
            let services_sec = service_mgr.prompt_section();
            match run_lead_chat_turn(
                &worktree,
                &branch,
                &state_dir,
                &lead,
                &repo_memory,
                trimmed,
                &pool,
                active_skill.as_ref(),
                skill_mode,
                verify_snapshot.as_deref(),
                &services_sec,
                session_access,
                ui,
            ) {
                Ok((turn, _rl)) => {
                    ui.reply_block_role(lead.backend.role(), lead_name, &turn.reply);
                    repo_memory.record_and_save(&state_dir, "Owner", MemoryKind::Chat, trimmed);
                    repo_memory.record_and_save(
                        &state_dir,
                        lead_name,
                        MemoryKind::Chat,
                        &turn.reply,
                    );

                    match turn.action.as_str() {
                        "start_service" => {
                            let requested = if turn.service_names.is_empty() {
                                service_mgr
                                    .catalog()
                                    .first()
                                    .map(|s| vec![s.name.clone()])
                                    .unwrap_or_default()
                            } else {
                                turn.service_names.clone()
                            };
                            if requested.is_empty() {
                                ui.step_rust(
                                    "DEV",
                                    "no runnable dev services detected in this repo",
                                    false,
                                );
                            } else {
                                for svc_name in requested {
                                    start_service_with_confirmation(
                                        &mut service_mgr,
                                        &mut repo_memory,
                                        &state_dir,
                                        &svc_name,
                                        false,
                                        session_access.is_lead_delegated(),
                                        ui,
                                    );
                                }
                            }
                        }
                        "stop_service" => {
                            stop_services_from_request(
                                &mut service_mgr,
                                &mut repo_memory,
                                &state_dir,
                                &turn.service_names,
                                ui,
                            );
                        }
                        "discuss_with_agy" => {
                            let rounds = turn
                                .rounds
                                .unwrap_or(default_rounds)
                                .clamp(1, MAX_DEBATE_ROUNDS);
                            run_discussion_flow(
                                &worktree,
                                &state_dir,
                                &lead,
                                &agy_cfg,
                                trimmed,
                                &turn.subagents,
                                rounds,
                                subagent_timeout_secs,
                                max_parallel_subagents,
                                approval_policy,
                                session_access,
                                &pool,
                                active_skill.as_ref(),
                                skill_mode,
                                verify_snapshot.as_deref(),
                                &mut repo_memory,
                                ui,
                            );
                        }
                        "build_plan" => {
                            ui.handoff(
                                lead.backend.role(),
                                AgentRole::Rust,
                                "moving into approved roadmap planner",
                            );
                            let mut a = session_args(
                                base_args,
                                &worktree,
                                &branch,
                                &state_dir,
                                engine_mode,
                                lead_provider,
                                dev_provider,
                                &codex_cfg,
                                &agy_lead_cfg,
                                &agy_cfg,
                                &claude_cfg,
                                &gemini_cfg,
                            );
                            a.command = Command::Plan;
                            a.execute = true;
                            a.goal = Some(trimmed.to_string());
                            a.skill = active_skill.as_ref().map(|s| s.id.clone());
                            if let Err(e) = run_plan(&a, ui) {
                                println!("  {} {}", ui.red("✕"), e);
                            }
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    println!("  {} {}", ui.red("✕"), e);
                }
            }
        } else {
            println!(
                "  {} Saved-plan mode has no active Lead chat. Use `/engine agy-solo` or `/engine dual`.",
                ui.amber("!")
            );
        }
        println!();
    }
    Ok(())
}

fn pick_engine_interactively(
    codex_probe: &crate::process::CliProbe,
    agy_probe: &crate::process::CliProbe,
    detected_clis: &[DetectedCli],
    state_dir: &Path,
    prefs: &mut EnginePreferences,
    ui: Ui,
) -> (EngineMode, LeadProvider, DevProvider) {
    let codex_status = if codex_probe.available {
        codex_probe.version.as_deref().unwrap_or("OK")
    } else {
        "NOT FOUND"
    };
    let agy_status = if agy_probe.available {
        agy_probe.version.as_deref().unwrap_or("OK")
    } else {
        "NOT FOUND"
    };
    let default_mode = if codex_probe.available {
        EngineMode::Dual
    } else {
        EngineMode::AgySolo
    };
    let default_num = if default_mode == EngineMode::Dual {
        "1"
    } else {
        "2"
    };

    ui.detected_clis_card(detected_clis);
    ui.engine_selector_card(codex_status, agy_status, codex_probe.available);
    print!(
        "  Select [1-3] (default {default_num}, saved to repo prefs — change anytime via /engine): "
    );
    let _ = io::stdout().flush();

    let mut input = String::new();
    let _ = io::stdin().read_line(&mut input);
    let chosen = match input.trim() {
        "1" => EngineMode::Dual,
        "2" => EngineMode::AgySolo,
        "3" => EngineMode::NoCodex,
        _ => default_mode,
    };

    let (lead_p, dev_p) = match chosen {
        EngineMode::Dual => pick_dual_providers_interactively(
            detected_clis,
            prefs.lead_provider.unwrap_or(LeadProvider::Codex),
            prefs.dev_provider.unwrap_or(DevProvider::Agy),
            ui,
        ),
        EngineMode::AgySolo => (LeadProvider::Agy, DevProvider::Agy),
        EngineMode::NoCodex => (
            LeadProvider::Codex,
            prefs.dev_provider.unwrap_or(DevProvider::Agy),
        ),
    };

    prefs.mode = Some(chosen);
    prefs.lead_provider = Some(lead_p);
    prefs.dev_provider = Some(dev_p);
    let _ = prefs.save(state_dir);
    ui.step_rust(
        "ENGINE",
        &format!(
            "selected '{}' (Lead={} · Dev={})",
            engine_pill_label(chosen, lead_p, dev_p),
            lead_p.as_str(),
            dev_p.as_str()
        ),
        true,
    );
    (chosen, lead_p, dev_p)
}

fn pick_dual_providers_interactively(
    detected_clis: &[DetectedCli],
    current_lead: LeadProvider,
    current_dev: DevProvider,
    ui: Ui,
) -> (LeadProvider, DevProvider) {
    let lead_candidates: Vec<&DetectedCli> =
        detected_clis.iter().filter(|c| c.kind.can_lead()).collect();
    let lead_rows: Vec<(String, String, String)> = lead_candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let active = if c.kind.to_lead_provider() == current_lead {
                " (current)"
            } else {
                ""
            };
            let status = if c.available {
                format!("READY ({}){active}", c.version.as_deref().unwrap_or("ok"))
            } else {
                format!("not installed{active}")
            };
            (
                (i + 1).to_string(),
                c.kind.display_name().to_string(),
                status,
            )
        })
        .collect();
    ui.settings_card(
        "DUAL ENGINE · STEP 1/2: PICK LEAD CLI (READ-ONLY)",
        &lead_rows,
        "Pick which installed AI CLI acts as read-only Architect / Reviewer (Enter = keep current).",
    );
    let l_sel = prompt_raw_choice(&format!("Lead CLI [1-{}]: ", lead_candidates.len()));
    let picked_lead = if let Ok(idx) = l_sel.parse::<usize>()
        && idx >= 1
        && idx <= lead_candidates.len()
    {
        lead_candidates[idx - 1].kind.to_lead_provider()
    } else if !l_sel.is_empty() {
        LeadProvider::parse_str(&l_sel).unwrap_or(current_lead)
    } else {
        current_lead
    };

    let dev_candidates: Vec<&DetectedCli> =
        detected_clis.iter().filter(|c| c.kind.can_dev()).collect();
    let dev_rows: Vec<(String, String, String)> = dev_candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let active = if c.kind.to_dev_provider() == Some(current_dev) {
                " (current)"
            } else {
                ""
            };
            let status = if c.available {
                format!("READY ({}){active}", c.version.as_deref().unwrap_or("ok"))
            } else {
                format!("not installed{active}")
            };
            (
                (i + 1).to_string(),
                c.kind.display_name().to_string(),
                status,
            )
        })
        .collect();
    ui.settings_card(
        "DUAL ENGINE · STEP 2/2: PICK DEV CLI (SANDBOXED CODER)",
        &dev_rows,
        "Pick which installed AI CLI implements milestones (Enter = keep current).",
    );
    let d_sel = prompt_raw_choice(&format!("Dev CLI [1-{}]: ", dev_candidates.len()));
    let picked_dev = if let Ok(idx) = d_sel.parse::<usize>()
        && idx >= 1
        && idx <= dev_candidates.len()
    {
        dev_candidates[idx - 1]
            .kind
            .to_dev_provider()
            .unwrap_or(current_dev)
    } else if !d_sel.is_empty() {
        DevProvider::parse_str(&d_sel).unwrap_or(current_dev)
    } else {
        current_dev
    };

    (picked_lead, picked_dev)
}

fn format_detected_cli_line(
    codex_probe: &crate::process::CliProbe,
    agy_probe: &crate::process::CliProbe,
    detected_clis: &[DetectedCli],
) -> String {
    let mut parts = vec![
        format!("codex: {}", fmt_probe(codex_probe)),
        format!("agy: {}", fmt_probe(agy_probe)),
    ];
    for c in detected_clis {
        if c.available && !matches!(c.kind.id(), "codex" | "agy") {
            parts.push(format!(
                "{}: ✓ {}",
                c.kind.id(),
                c.version.as_deref().unwrap_or("ready")
            ));
        }
    }
    parts.join(" · ")
}

fn engine_pill_label(mode: EngineMode, lead: LeadProvider, dev: DevProvider) -> String {
    match mode {
        EngineMode::AgySolo => "agy-solo".to_string(),
        EngineMode::NoCodex => "no-codex".to_string(),
        EngineMode::Dual => {
            if lead == LeadProvider::Codex && dev == DevProvider::Agy {
                "dual".to_string()
            } else {
                format!("dual:{}+{}", lead.as_str(), dev.as_str())
            }
        }
    }
}

/// Executes approved or auto-detected project checks safely via `qtr` argv arrays (no shell
/// interpolation) and returns a bounded summary that Lead & `/discuss` sub-agents can cite as verified facts.
fn run_interactive_verify(
    worktree: &Path,
    cfg_path: Option<&Path>,
    auto_run: bool,
    ui: Ui,
) -> Option<String> {
    let mut checks: Vec<CheckCommand> = Vec::new();
    let source_label = if let Some(path) = cfg_path
        && let Ok(cfg) = Config::load(path)
    {
        for m in &cfg.milestones {
            for c in &m.checks {
                let dup = checks
                    .iter()
                    .any(|e| e.program == c.program && e.args == c.args && e.cwd == c.cwd);
                if !dup {
                    checks.push(c.clone());
                }
            }
        }
        format!("roadmap ({})", path.display())
    } else {
        String::new()
    };

    let source = if !checks.is_empty() {
        source_label
    } else {
        let detected = detect_project_stack(worktree);
        checks = detected.checks;
        let label = if detected.stacks.is_empty() {
            "generic".to_string()
        } else {
            detected.stacks.join(", ")
        };
        format!("auto-detected stack ({label})")
    };

    if checks.is_empty() {
        ui.step_rust(
            "VERIFY",
            "no check commands found for this repository",
            false,
        );
        return None;
    }

    let preview_lines: Vec<String> = checks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let cmd = format!("{} {}", c.program, c.args.join(" "))
                .trim()
                .to_string();
            let loc = c
                .cwd
                .as_deref()
                .map(|d| format!(" (in {d})"))
                .unwrap_or_default();
            format!("{}. {} — `{cmd}`{loc}", i + 1, c.name)
        })
        .collect();
    ui.notice_card(
        &format!("QTR VERIFY · {} CHECK(S) FROM {source}", checks.len()),
        &preview_lines,
        Tone::Info,
    );

    if !auto_run && io::stdin().is_terminal() {
        let ans = prompt_raw_choice("Run these check(s) locally via QTR? [Y/n]: ");
        if matches!(
            ans.to_ascii_lowercase().as_str(),
            "n" | "no" | "q" | "cancel"
        ) {
            ui.step_rust("VERIFY", "cancelled by owner", true);
            return None;
        }
    }

    let mut passed = 0usize;
    let mut report_lines = vec![
        "Coordinator-Verified Local Check Results (executed directly by QTR via safe argv arrays — cite as verified facts):".to_string(),
    ];

    for c in &checks {
        let run_dir = match c.cwd {
            Some(ref rel) => worktree.join(rel),
            None => worktree.to_path_buf(),
        };
        let cmd_str = format!("{} {}", c.program, c.args.join(" "))
            .trim()
            .to_string();
        match run_command_bounded(
            &c.program,
            &c.args,
            &run_dir,
            None,
            Duration::from_secs(180),
        ) {
            Ok(out) => {
                let ok = out.exit_code == Some(0);
                if ok {
                    passed += 1;
                }
                ui.step_rust(
                    "CHECK",
                    &format!(
                        "{}  {} ({:.1}s)",
                        c.name,
                        if ok { "PASS" } else { "FAIL" },
                        out.elapsed.as_secs_f64()
                    ),
                    ok,
                );
                let snippet = if ok {
                    "(passed)".to_string()
                } else {
                    sanitize_failure_snippet(&out.stdout, &out.stderr, 400)
                };
                report_lines.push(format!(
                    "- {} (`{cmd_str}`): exit={:?} passed={} ({:.1}s) {}",
                    c.name,
                    out.exit_code,
                    ok,
                    out.elapsed.as_secs_f64(),
                    snippet
                ));
            }
            Err(e) => {
                ui.step_rust("CHECK", &format!("{}  ERROR: {e}", c.name), false);
                report_lines.push(format!("- {} (`{cmd_str}`): ERROR: {e}", c.name));
            }
        }
    }

    let total = checks.len();
    ui.step_rust(
        "VERIFY",
        &format!("{passed}/{total} check(s) passed"),
        passed == total,
    );
    Some(report_lines.join("\n"))
}

fn build_session_lead(
    mode: EngineMode,
    lead_provider: LeadProvider,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    claude_cfg: &GenericCliConfig,
    gemini_cfg: &GenericCliConfig,
) -> Option<LeadEngine> {
    let backend = LeadBackend::from_engine(mode, lead_provider)?;
    Some(
        LeadEngine::new(backend, codex_cfg.clone(), agy_lead_cfg.clone())
            .with_generic_clis(claude_cfg.clone(), gemini_cfg.clone()),
    )
}

#[allow(clippy::too_many_arguments)]
fn models_summary(
    mode: EngineMode,
    lead_provider: LeadProvider,
    dev_provider: DevProvider,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    claude_cfg: &GenericCliConfig,
    gemini_cfg: &GenericCliConfig,
) -> String {
    let dev_desc = match dev_provider {
        DevProvider::Agy => format!("AGY={} ({})", agy_cfg.model, agy_cfg.effort),
        DevProvider::Claude => format!(
            "Claude={}",
            claude_cfg.model.as_deref().unwrap_or("default")
        ),
        DevProvider::Gemini => format!(
            "Gemini={}",
            gemini_cfg.model.as_deref().unwrap_or("default")
        ),
    };
    match mode {
        EngineMode::Dual => {
            let lead_desc = match lead_provider {
                LeadProvider::Codex => format!("Codex={}", codex_cfg.model),
                LeadProvider::Agy => format!(
                    "AGY-Lead={} ({}, plan)",
                    agy_lead_cfg.model, agy_lead_cfg.effort
                ),
                LeadProvider::Claude => format!(
                    "Claude-Lead={}",
                    claude_cfg.model.as_deref().unwrap_or("default")
                ),
                LeadProvider::Gemini => format!(
                    "Gemini-Lead={}",
                    gemini_cfg.model.as_deref().unwrap_or("default")
                ),
            };
            format!("{lead_desc} · {dev_desc}")
        }
        EngineMode::AgySolo => format!(
            "AGY-Lead={} ({}, plan) · AGY-Dev={} ({})",
            agy_lead_cfg.model, agy_lead_cfg.effort, agy_cfg.model, agy_cfg.effort
        ),
        EngineMode::NoCodex => format!("Lead=none (saved-plan) · {dev_desc}"),
    }
}

fn build_skill_briefs(skill: &SkillPack, topic: &str) -> Vec<SubagentBrief> {
    let sk = Some(skill.id.clone());
    match skill.id.as_str() {
        "security-audit" => vec![
            SubagentBrief {
                name: "auth-rls".to_string(),
                role: "Auth & tenant isolation".to_string(),
                task: format!(
                    "Review authentication, authorization, and tenant isolation for: {topic}"
                ),
                skill: sk.clone(),
                skill_note: None,
            },
            SubagentBrief {
                name: "input-secrets".to_string(),
                role: "Input & secrets reviewer".to_string(),
                task: format!(
                    "Review injection risks, validation, and secret leakage for: {topic}"
                ),
                skill: sk.clone(),
                skill_note: None,
            },
            SubagentBrief {
                name: "negative-qa".to_string(),
                role: "Security QA reviewer".to_string(),
                task: format!(
                    "Identify missing negative tests, races, and replay gaps for: {topic}"
                ),
                skill: sk,
                skill_note: None,
            },
        ],
        "release-readiness" => vec![
            SubagentBrief {
                name: "release-prep".to_string(),
                role: "Release preparation".to_string(),
                task: format!("Audit artifacts, migrations, entrypoints, and gates for: {topic}"),
                skill: sk.clone(),
                skill_note: None,
            },
            SubagentBrief {
                name: "ops-qa".to_string(),
                role: "Operational QA".to_string(),
                task: format!("Audit probes, rollback/DR, monitoring, and blockers for: {topic}"),
                skill: sk,
                skill_note: None,
            },
        ],
        _ => vec![
            SubagentBrief {
                name: "specialist-1".to_string(),
                role: format!("{} analyst", skill.id),
                task: format!("Analyze core design, edge cases, and concrete actions for: {topic}"),
                skill: sk.clone(),
                skill_note: None,
            },
            SubagentBrief {
                name: "specialist-qa".to_string(),
                role: "Independent QA".to_string(),
                task: format!(
                    "Challenge assumptions and define verification criteria for: {topic}"
                ),
                skill: sk,
                skill_note: None,
            },
        ],
    }
}

#[allow(clippy::too_many_arguments)]
fn run_discussion_flow(
    worktree: &Path,
    state_dir: &Path,
    lead: &LeadEngine,
    agy_cfg: &AgyConfig,
    user_request: &str,
    briefs: &[SubagentBrief],
    max_rounds: u32,
    subagent_timeout_secs: u64,
    max_parallel_subagents: usize,
    approval_policy: ApprovalPolicy,
    session_access: SessionAccess,
    enabled_skills: &[SkillPack],
    pinned_skill: Option<&SkillPack>,
    skill_mode: SkillRoutingMode,
    verify_snapshot: Option<&str>,
    repo_memory: &mut RepoMemory,
    ui: Ui,
) {
    let max_rounds = max_rounds.clamp(1, MAX_DEBATE_ROUNDS);
    let mut round = 1u32;
    let lead_name = lead.backend.display_name();
    let lead_role = lead.backend.role();
    let lead_model = lead.active_model(None);
    let total_agents = briefs.len().min(MAX_SUBAGENTS);

    ui.milestone_divider(
        &format!("ROUND {round}/{max_rounds}"),
        "Initial AGY Sub-Agent Briefs",
    );
    ui.handoff(
        lead_role,
        AgentRole::Agy,
        &format!(
            "spawning {total_agents} {} sub-agent(s) (max {max_parallel_subagents} parallel, {subagent_timeout_secs}s limit)",
            session_access.as_str()
        ),
    );
    let mut outcomes = run_parallel_agy_discussion(
        worktree,
        agy_cfg,
        briefs,
        enabled_skills,
        pinned_skill,
        skill_mode,
        verify_snapshot,
        session_access,
        subagent_timeout_secs,
        max_parallel_subagents,
        ui,
    );
    let task_hints: Vec<String> = briefs
        .iter()
        .take(MAX_SUBAGENTS)
        .map(|b| b.task.clone())
        .collect();
    let mut total_tok_all: u64 = 0;
    let mut total_think_all: u64 = 0;

    loop {
        handle_denied_actions(
            worktree,
            state_dir,
            lead,
            agy_cfg,
            user_request,
            &task_hints,
            &mut outcomes,
            subagent_timeout_secs,
            approval_policy,
            session_access,
            ui,
        );

        let ok_count = outcomes.iter().filter(|o| o.ok).count();
        if ok_count == 0 {
            ui.notice_card(
                "ROUND STOPPED — NO REPLIES",
                &[
                    format!(
                        "All {}/{} sub-agent(s) failed or timed out in round {round}/{max_rounds}.",
                        outcomes.len(),
                        outcomes.len()
                    ),
                    "Skipped Lead synthesis to save quota & time.".to_string(),
                    "Try: `/timeout 420` (longer limit), `/concurrency 2` (fewer parallel calls), or ask with 3 specialists / 3 rounds."
                        .to_string(),
                ],
                Tone::Warn,
            );
            return;
        }
        let round_tok: u64 = outcomes.iter().filter_map(|o| o.total_tokens).sum();
        let round_think: u64 = outcomes.iter().filter_map(|o| o.thinking_tokens).sum();
        total_tok_all += round_tok;
        total_think_all += round_think;

        ui.handoff(
            AgentRole::Agy,
            lead_role,
            &format!(
                "round {round}/{max_rounds}: sending {ok_count}/{} reply(s) · AGY {total_tok_all} tok ({total_think_all} thinking)",
                outcomes.len()
            ),
        );

        let verify_ctx = verify_snapshot.map(|v| format!("\n\n{v}"));
        let step = match run_lead_debate_step(
            worktree,
            state_dir,
            lead,
            user_request,
            &outcomes,
            round,
            max_rounds,
            session_access,
            verify_ctx.as_deref(),
            ui,
        ) {
            Ok(s) => s,
            Err(e) => {
                println!("  {} {}", ui.red("✕"), e);
                return;
            }
        };

        // Filter out any hallucinated sub-agent indices (e.g. SA-4 when only SA-1..SA-3 exist).
        let valid_follow_ups: Vec<_> = step
            .follow_ups
            .into_iter()
            .filter(|fu| outcomes.iter().any(|o| o.index == fu.index))
            .collect();

        if step.action == "conclude" || round >= max_rounds || valid_follow_ups.is_empty() {
            ui.reply_block_role(
                lead_role,
                &format!("{lead_name} (FINAL SUMMARY · ROUND {round}/{max_rounds})"),
                &step.reply,
            );
            repo_memory.record_and_save(
                state_dir,
                &format!("{lead_name} (multi-round synthesis)"),
                MemoryKind::Discussion,
                &step.reply,
            );
            if session_access != SessionAccess::ReadOnly
                && let Ok(changed) = git::changed_paths(worktree)
                && !changed.is_empty()
            {
                let preview = changed
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let suffix = if changed.len() > 8 {
                    format!(" (+{} more)", changed.len() - 8)
                } else {
                    String::new()
                };
                ui.step_rust(
                    "FILES",
                    &format!(
                        "{} file(s) modified/created in {} mode: {preview}{suffix} (inspect with /diff)",
                        changed.len(),
                        session_access.as_str()
                    ),
                    true,
                );
            }
            return;
        }

        // Follow-up round: Lead replies directly back to AGY sub-agents via `--conversation <id>`!
        ui.reply_block_role(
            lead_role,
            &format!("{lead_name} (ROUND {round} REVIEW → FOLLOW-UP)"),
            &step.reply,
        );
        for fu in &valid_follow_ups {
            ui.step_lead(
                lead_role,
                &format!("ASK SA-{}", fu.index),
                &lead_model,
                &fu.message,
            );
        }

        round += 1;
        ui.milestone_divider(
            &format!("ROUND {round}/{max_rounds}"),
            &format!("{lead_name} Follow-Up Debate"),
        );
        let resumed_count = valid_follow_ups
            .iter()
            .filter(|fu| {
                outcomes
                    .iter()
                    .find(|o| o.index == fu.index)
                    .is_some_and(|o| o.conversation_id.is_some())
            })
            .count();
        ui.handoff(
            lead_role,
            AgentRole::Agy,
            &format!(
                "sending {} follow-up(s) ({resumed_count} via --conversation resume)",
                valid_follow_ups.len()
            ),
        );

        let next_outcomes = run_parallel_agy_followups(
            worktree,
            agy_cfg,
            &outcomes,
            &valid_follow_ups,
            round,
            max_rounds,
            session_access,
            subagent_timeout_secs,
            max_parallel_subagents,
            ui,
        );
        for updated in next_outcomes {
            if let Some(slot) = outcomes.iter_mut().find(|o| o.index == updated.index) {
                *slot = updated;
            } else {
                outcomes.push(updated);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_denied_actions(
    worktree: &Path,
    state_dir: &Path,
    lead: &LeadEngine,
    agy_cfg: &AgyConfig,
    user_request: &str,
    task_hints: &[String],
    outcomes: &mut [SubagentOutcome],
    subagent_timeout_secs: u64,
    approval_policy: ApprovalPolicy,
    session_access: SessionAccess,
    ui: Ui,
) {
    let effective_policy = if session_access.is_lead_delegated() {
        ApprovalPolicy::Codex
    } else {
        approval_policy
    };
    if effective_policy == ApprovalPolicy::Deny {
        return;
    }
    let lead_name = lead.backend.display_name();
    let lead_role = lead.backend.role();
    let lead_model = lead.active_model(None);

    for (idx, outcome) in outcomes.iter_mut().enumerate() {
        if outcome.ok || outcome.denied_actions.is_empty() {
            continue;
        }
        let brief_task = task_hints
            .get(idx)
            .map(String::as_str)
            .unwrap_or(user_request);
        ui.handoff(
            AgentRole::Agy,
            lead_role,
            &format!(
                "[SA-{}] permission denied ({}) — asking {lead_name}",
                outcome.index,
                outcome.denied_actions.join(", ")
            ),
        );
        match run_lead_permission_review(worktree, state_dir, lead, outcome, brief_task, ui) {
            Ok(dec) => {
                ui.step_lead(
                    lead_role,
                    "APPROVAL",
                    &lead_model,
                    &format!("{} — {}", dec.decision, dec.reason),
                );
                let revised = dec
                    .revised_task
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(brief_task);
                match dec.decision.as_str() {
                    "APPROVE_RETRY_NO_TOOLS" => {
                        ui.handoff(
                            lead_role,
                            AgentRole::Agy,
                            "retrying once in plan mode (no Bash/tools)",
                        );
                        *outcome = retry_single_agy_subagent(
                            worktree,
                            agy_cfg,
                            outcome,
                            "plan",
                            revised,
                            subagent_timeout_secs,
                            ui,
                        );
                    }
                    "APPROVE_AUTO_SANDBOX" => {
                        let allowed = match effective_policy {
                            ApprovalPolicy::Codex => {
                                if session_access.is_lead_delegated() {
                                    ui.step_rust(
                                        "LEAD-APPROVED",
                                        &format!(
                                            "auto-approved [SA-{}] retry in --mode auto --sandbox (full access active)",
                                            outcome.index
                                        ),
                                        true,
                                    );
                                }
                                true
                            }
                            ApprovalPolicy::Ask => ask_owner_yes_no(&format!(
                                "Allow {lead_name}-approved retry of [SA-{}] in --mode auto --sandbox? [y/N]: ",
                                outcome.index
                            )),
                            ApprovalPolicy::Deny => false,
                        };
                        if allowed {
                            ui.handoff(
                                lead_role,
                                AgentRole::Agy,
                                "retrying once in --mode auto --sandbox",
                            );
                            *outcome = retry_single_agy_subagent(
                                worktree,
                                agy_cfg,
                                outcome,
                                "auto",
                                revised,
                                subagent_timeout_secs,
                                ui,
                            );
                        } else {
                            ui.step_rust("APPROVAL", "elevated retry declined by owner", false);
                        }
                    }
                    _ => {
                        ui.step_rust("APPROVAL", "Lead denied retry", false);
                    }
                }
            }
            Err(e) => {
                println!("  {} {}", ui.red("✕"), e);
            }
        }
    }
}

fn parse_discuss_args(arg_rest: &str, default_rounds: u32) -> (u32, String) {
    let mut parts = arg_rest.split_whitespace();
    if let Some(first) = parts.next()
        && let Ok(n) = first.parse::<u32>()
        && (1..=MAX_DEBATE_ROUNDS).contains(&n)
    {
        let rest: Vec<&str> = parts.collect();
        return (n, rest.join(" "));
    }
    (default_rounds, arg_rest.to_string())
}

fn approval_label(policy: ApprovalPolicy) -> &'static str {
    match policy {
        ApprovalPolicy::Ask => "ask",
        ApprovalPolicy::Codex => "codex",
        ApprovalPolicy::Deny => "deny",
    }
}

fn ask_owner_yes_no(prompt: &str) -> bool {
    print!("  {prompt}");
    if io::stdout().flush().is_err() {
        return false;
    }
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn fmt_probe(probe: &crate::process::CliProbe) -> String {
    if probe.available {
        format!("✓ {}", probe.version.as_deref().unwrap_or("found"))
    } else {
        "✕ not found".to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn session_args(
    base: &CliArgs,
    worktree: &Path,
    branch: &str,
    state_dir: &Path,
    engine_mode: EngineMode,
    lead_provider: LeadProvider,
    dev_provider: DevProvider,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    claude_cfg: &GenericCliConfig,
    gemini_cfg: &GenericCliConfig,
) -> CliArgs {
    let mut a = base.clone();
    a.worktree = Some(worktree.to_path_buf());
    a.branch = Some(branch.to_string());
    a.state_dir = Some(state_dir.to_path_buf());
    a.engine = Some(engine_mode.as_str().to_string());
    a.lead_provider = Some(lead_provider.as_str().to_string());
    a.dev_provider = Some(dev_provider.as_str().to_string());
    a.codex_bin = Some(codex_cfg.bin.clone());
    a.agy_bin = Some(agy_cfg.bin.clone());
    a.claude_bin = Some(claude_cfg.bin.clone());
    a.gemini_bin = Some(gemini_cfg.bin.clone());
    a.codex_model = Some(codex_cfg.model.clone());
    a.agy_model = Some(agy_cfg.model.clone());
    a.lead_model = Some(match engine_mode {
        EngineMode::AgySolo => agy_lead_cfg.model.clone(),
        _ => codex_cfg.model.clone(),
    });
    a.lead_effort = Some(match engine_mode {
        EngineMode::AgySolo => agy_lead_cfg.effort.clone(),
        _ => codex_cfg.reasoning_effort.clone(),
    });
    a.dev_model = Some(agy_cfg.model.clone());
    a
}

fn find_session_config(base: &CliArgs, worktree: &Path, state_dir: &Path) -> Option<PathBuf> {
    if let Some(ref p) = base.config {
        return Some(p.clone());
    }
    let local = worktree.join("qtr.toml");
    if local.exists() {
        return Some(local);
    }
    let state_cfg = state_dir.join("roadmap.toml");
    if state_cfg.exists() {
        return Some(state_cfg);
    }
    None
}

fn apply_overrides(cfg: &mut Config, args: &CliArgs) {
    if let Some(ref raw) = args.engine
        && let Ok(mode) = EngineMode::parse_str(raw)
    {
        cfg.engine.set_mode(mode);
    }
    if let Some(ref raw) = args.lead_provider
        && let Ok(lp) = LeadProvider::parse_str(raw)
    {
        cfg.engine.lead_provider = lp;
    }
    if let Some(ref raw) = args.dev_provider
        && let Ok(dp) = DevProvider::parse_str(raw)
    {
        cfg.engine.dev_provider = dp;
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
    if let Some(ref e) = args.lead_effort {
        match cfg.engine.mode {
            EngineMode::AgySolo => cfg.agy_lead.effort = e.clone(),
            _ => cfg.codex.reasoning_effort = e.clone(),
        }
    }
}

fn on_off(v: bool) -> &'static str {
    if v { "ON" } else { "OFF" }
}

fn print_help(ui: Ui) {
    println!(
        "\n  {}",
        ui.bold("COMMANDS (type / for live autocomplete hints)")
    );
    let rows = [
        (
            "<text>",
            "Chat naturally with active Lead (Codex or AGY-Lead)",
        ),
        (
            "/model [lead] [dev]",
            "Interactive model picker, custom IDs & effort (saved)",
        ),
        (
            "/config [reset]",
            "Full interactive settings dashboard (saved per repo)",
        ),
        (
            "/engine [mode]",
            "Pick/switch CLI pair: dual | agy-solo | claude+agy | ...",
        ),
        (
            "/access [mode]",
            "Switch read-only / edit / auto / full (confirms)",
        ),
        (
            "/readonly [on|off]",
            "Quickly lock or unlock read-only mode (asks confirmation)",
        ),
        (
            "/lead-model [m] [e]",
            "Set Lead model (and optional effort) — persisted",
        ),
        (
            "/dev-model [m] [e]",
            "Set Developer AGY model (and optional effort) — persisted",
        ),
        (
            "/lead-effort [lvl]",
            "Set Lead effort: none|low|medium|high|xhigh|max",
        ),
        (
            "/dev-effort [lvl]",
            "Set Dev effort: none|low|medium|high|xhigh|max",
        ),
        (
            "/skills",
            "Interactive ON/OFF skill checklist & routing mode",
        ),
        (
            "/skill [cmd|name]",
            "search/import/install/show/enable/disable/mode skills",
        ),
        (
            "/dev [start|stop|logs]",
            "Manage background dev servers (popout logs, auto-stop)",
        ),
        (
            "/verify [run|clear]",
            "Run repo tests safely & attach results to AI",
        ),
        (
            "/discuss [N] [topic]",
            "Multi-round debate (1-5) with AGY sub-agents -> Lead",
        ),
        ("/rounds <1-5>", "Set default max debate rounds (saved)"),
        (
            "/timeout <secs>",
            "Set sub-agent timeout 30-900s (default 240)",
        ),
        (
            "/concurrency <1-6>",
            "Max parallel sub-agents per wave (default 3)",
        ),
        ("/plan [goal]", "Interactive Lead Q&A -> approve roadmap"),
        ("/run [N]", "Execute approved roadmap (default 1 milestone)"),
        (
            "/doctor [live]",
            "Check CLIs, git, locks, toolchains & stack",
        ),
        ("/limit [live]", "Show Lead & Dev limits/quota cards"),
        ("/diff [ref]", "Show commits & diff stat since ref"),
        (
            "/undo [ref] [exec]",
            "Safe rollback (backup branch, dry-run first)",
        ),
        ("/report [path]", "Export QTR-REPORT.md from ledger & git"),
        ("/status", "Show latest checkpoint card & roadmap"),
        ("/roadmap", "Display current approved roadmap"),
        ("/init", "Create starter roadmap.toml with stack detection"),
        (
            "/memory [search|clear]",
            "Inspect or BM25-search persistent per-repo memory",
        ),
        (
            "/reset [yes]",
            "Forget saved repo memory (asks first; keeps files/git/prefs)",
        ),
        (
            "/help [cmd]",
            "Show commands, or `/help <cmd>` to see what it changes",
        ),
        (
            "/exec on|off",
            "Toggle live CLI execution (default ON in shell)",
        ),
        ("/dry", "Switch to offline dry-run mode"),
        (
            "/commit on|off",
            "Toggle local-only commit on ACCEPT (saved)",
        ),
        (
            "/qa-gate on|off",
            "Toggle isolated AGY QA gate on /run (saved)",
        ),
        (
            "/parallel on|off",
            "Toggle parallel read-only checks (saved)",
        ),
        (
            "/fail-fast on|off",
            "Toggle fail-fast sibling check cancel (saved)",
        ),
        (
            "/approvals ask|codex|deny",
            "Control Lead approval of AGY denied_actions (saved)",
        ),
        (
            "/show-quota on|off",
            "Toggle live `agy usage` check on /run (saved)",
        ),
        ("/quit", "Exit interactive session"),
    ];
    for (cmd, desc) in rows {
        println!("  {}  {}", ui.white(&format!("{cmd:<24}")), ui.muted(desc));
    }
    println!(
        "\n  {}  {}",
        ui.brand("▸"),
        ui.muted("Unsure what a command affects? Run `/help <command>` (e.g. `/help reset`, `/help undo`, `/help config`).")
    );
    println!(
        "  {} {} {}",
        ui.brand("◆"),
        ui.brand_wordmark(),
        ui.dim(concat!(
            "· QTR v",
            env!("CARGO_PKG_VERSION"),
            " Multi-Engine AI Coordinator"
        ))
    );
}

fn print_command_guide(raw_cmd: &str, ui: Ui) {
    let key = raw_cmd.trim().trim_start_matches('/').to_ascii_lowercase();
    let guide: Option<(&str, &str, &str, &str, &str)> = match key.as_str() {
        "memory" | "mem" => Some((
            "/memory",
            "Inspects or runs local Rust BM25 search on persistent per-repo memory (`<state_dir>/memory.json`).",
            "Read-only unless you run `/memory clear` (which prompts like `/reset`). Uses a strict ~800-token 3-tier prompt budget (Hot Window + BM25 Recall + Rolling Digest).",
            "Never modifies repository code, Git commits, or sends extra AI tokens for memory retrieval.",
            "/memory   |   /memory search allowNegative   |   /memory clear",
        )),
        "reset" => Some((
            "/reset",
            "Clears persistent per-repo conversation memory (`<state_dir>/memory.json`) so the AI forgets prior sessions and starts fresh.",
            "Deletes saved chat/audit turns in `memory.json` ONLY (asks confirmation in interactive terminal).",
            "Repo code files, Git commits, roadmap.toml, checkpoints, and preferences.toml.",
            "/reset   |   /reset yes",
        )),
        "config" | "setup" | "customize" | "settings" => Some((
            "/config",
            "Opens the interactive settings dashboard to customize engine, models, rounds, timeouts, and safety flags.",
            "Saves choices to `<state_dir>/preferences.toml` for this repository (`/config reset` deletes preferences.toml only).",
            "Your repository source files, Git history, and current chat memory.",
            "/config   |   /config reset",
        )),
        "model" | "models" | "lead-model" | "dev-model" | "lead-effort" | "dev-effort" => Some((
            "/model",
            "Switches Lead and Developer AI models and reasoning effort levels (with numbered picker or custom ID).",
            "Active session models and `<state_dir>/preferences.toml`.",
            "Repository files, Git commits, and roadmaps.",
            "/model   |   /lead-model gemini-neon high   |   /dev-model gemini-helium medium",
        )),
        "access" | "readonly" | "ro" | "permissions" => Some((
            "/access · /readonly",
            "Controls session access: `read-only` (default), `edit` (sandboxed file edits), `auto` (sandboxed edits + local commands), or `full` (session-only Lead-delegated approvals).",
            "Asks explicit confirmation before leaving `read-only`. `full` lets Lead auto-approve repo-detected dev server starts/stops, sub-agent retries, and technical clarifications — and auto-locks on exit (never saved to preferences.toml).",
            "`--sandbox` ALWAYS stays ON; Lead stays read-only; only repo-detected argv services run; no `git push`, `git reset --hard`, `--dangerously-*`, `--yolo`, or secrets.",
            "/access   |   /access edit   |   /access auto   |   /access full   |   /readonly on",
        )),
        "engine" => Some((
            "/engine",
            "Scans installed AI CLIs (`agy`, `codex`, `claude`, `gemini`) and lets you pick Dual (custom Lead + Dev pair), AGY-Solo, or Saved-Plan mode.",
            "Active Lead/Dev providers and `<state_dir>/preferences.toml`.",
            "Repository files, Git commits, and chat history.",
            "/engine   |   /engine dual   |   /engine claude+agy   |   /engine agy-solo",
        )),
        "dev" | "serve" | "servers" => Some((
            "/dev",
            "Starts, monitors, tails logs, pops out a terminal log viewer, or cleanly stops background dev servers (e.g. `frontend`, `backend`, `dev`) without blocking chat.",
            "Runs in isolated OS process groups/trees (Unix `setsid`, Windows `taskkill /T /F`), streams redacted logs to `<state_dir>/services/<name>.log`, asks confirmation before starting, and auto-stops all servers on `/quit`.",
            "AI stays sandboxed; only repo-detected argv scripts run (zero shell interpolation); Lead can also propose starting/stopping services via natural chat.",
            "/dev   |   /dev start frontend   |   /dev logs frontend   |   /dev popout frontend   |   /dev stop all",
        )),
        "verify" | "test" | "checks" => Some((
            "/verify",
            "Runs approved roadmap or auto-detected project test commands safely via QTR argv arrays and attaches the verified pass/fail results into Lead & `/discuss` sub-agent context.",
            "Executes your local test suite(s) read-only and caches the summary in this session.",
            "Zero AI shell execution, `--sandbox` stays ON, never edits code or runs git commits.",
            "/verify   |   /verify run   |   /verify clear",
        )),
        "undo" | "rollback" => Some((
            "/undo",
            "Safely previews or reverts Git commits back to a reference commit.",
            "Dry-run by default (changes nothing). With `execute`: creates a `qtr-backup/<epoch>` branch first, restores tracked files, and runs `git revert`.",
            "Untracked files are NEVER deleted; backup branch preserves prior HEAD; never force-pushes.",
            "/undo HEAD~1   |   /undo HEAD~1 execute",
        )),
        "discuss" => Some((
            "/discuss",
            "Launches a bounded 1-5 round read-only debate with parallel AGY specialist sub-agents and Lead synthesis.",
            "Appends final synthesis to in-memory chat history (uses model quota).",
            "Strictly read-only (`--mode plan --sandbox`); NEVER edits repo files or runs commits.",
            "/discuss 3 audit auth and tenant isolation",
        )),
        "plan" => Some((
            "/plan",
            "Runs read-only Q&A with Lead to design a structured milestone roadmap, requiring explicit `APPROVE` before saving.",
            "Writes `<state_dir>/roadmap.toml` ONLY after you type `APPROVE`.",
            "Never edits repository source code or Git history.",
            "/plan harden billing and add negative tests",
        )),
        "run" => Some((
            "/run",
            "Executes owner-approved milestone(s): Lead plan -> AGY code edits -> Rust scope/test checks -> Lead review.",
            "Edits ONLY files inside milestone `allowed_paths`; creates a local Git commit only if `/commit on` and Lead returns `ACCEPT`.",
            "Files outside `allowed_paths`, remote Git branches (never `git push`), and global settings.",
            "/run   |   /run 2",
        )),
        "skill" | "skills" => Some((
            "/skills · /skill",
            "Manages `SKILL.md` / `.md` skill packs with progressive per-sub-agent routing: Lead sees only enabled 1-line descriptions (~20 tok each) and assigns 0–1 skill per sub-agent.",
            "ON/OFF toggles & routing mode (`auto` | `manual`) save in `preferences.toml`. `/skill install` & `/skill import` preview and confirm before writing pure Markdown only.",
            "Disabled skills are hidden from Lead. Remote fetch is HTTPS-only with size cap; scripts are never copied or run; `--sandbox` & `allowed_paths` stay enforced.",
            "/skills   |   /skill search <q> [--online]   |   /skill import   |   /skill install <src>   |   /skill show <id>   |   /skill disable <id>   |   /skill mode auto|manual",
        )),
        "timeout" | "concurrency" | "rounds" => Some((
            "/timeout · /concurrency · /rounds",
            "Tunes sub-agent debate behavior: per-agent timeout (30-900s), parallel wave size (1-6), and default debate rounds (1-5).",
            "Session values and `<state_dir>/preferences.toml`.",
            "Repository files, Git commits, and chat history.",
            "/timeout 360   |   /concurrency 2   |   /rounds 4",
        )),
        "commit" => Some((
            "/commit",
            "Toggles automatic local-only Git commits when a `/run` milestone passes checks and Lead returns `ACCEPT`.",
            "Session flag + `preferences.toml` (when ON, `/run` commits accepted milestones locally).",
            "Never runs `git push`, `git reset --hard`, or modifies remote branches.",
            "/commit on   |   /commit off",
        )),
        "exec" | "dry" => Some((
            "/exec · /dry",
            "Toggles live AI CLI execution vs offline dry-run preview.",
            "Session execution flag only (interactive `qtr` starts LIVE by default).",
            "In DRY mode, zero AI CLI calls and zero repo/state writes occur.",
            "/dry   |   /exec on   |   /exec off",
        )),
        "update" | "version" => Some((
            "/update",
            "Checks the latest published GitHub Release for QT-LabX/qtr, shows release notes summary, and gives safe update commands.",
            "Refreshes the 24h update cache at `~/.config/qtr/update-check.json` (`%APPDATA%\\qtr\\update-check.json` on Windows).",
            "Read-only HTTPS GET (no telemetry); never auto-overwrites your binary. Disable startup checks with `QTR_NO_UPDATE_CHECK=1`.",
            "/update   |   qtr update   |   qtr --version",
        )),
        "doctor" | "limit" | "limits" | "diff" | "report" | "status" | "roadmap" => Some((
            "Inspection Commands",
            "Read-only diagnostics: `/doctor` checks CLIs & stack, `/limit` shows quota, `/diff` shows git diff, `/report` exports `QTR-REPORT.md`, `/status` shows latest checkpoint.",
            "`/report` writes `QTR-REPORT.md`; all others only print to terminal.",
            "Never modifies source code or Git commits.",
            "/doctor   |   /limit live   |   /diff HEAD~1   |   /report",
        )),
        _ => None,
    };

    match guide {
        Some((title, action, changes, safe, usage)) => {
            ui.notice_card(
                &format!("COMMAND GUIDE · {title}"),
                &[
                    format!("Action:   {action}"),
                    format!("Changes:  {changes}"),
                    format!("Safe:     {safe}"),
                    format!("Usage:    {usage}"),
                ],
                Tone::Info,
            );
        }
        None => {
            println!(
                "  {} No detailed guide for '/{key}'. Run {} to see all commands.",
                ui.amber("!"),
                ui.white("/help")
            );
        }
    }
}

fn toggle_flag(arg: &str, current: bool) -> bool {
    match arg.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" | "enable" => true,
        "off" | "false" | "no" | "0" | "disable" => false,
        _ => !current,
    }
}

fn parse_approval_policy(raw: Option<&str>) -> ApprovalPolicy {
    match raw.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("codex") | Some("lead") => ApprovalPolicy::Codex,
        Some("deny") | Some("off") => ApprovalPolicy::Deny,
        _ => ApprovalPolicy::Ask,
    }
}

fn parse_lead_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn parse_dev_effort(raw: &str) -> Option<&'static str> {
    parse_lead_effort(raw)
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    let trimmed = item.trim();
    if !trimmed.is_empty() && !list.iter().any(|x| x == trimmed) {
        list.push(trimmed.to_string());
    }
}

fn lead_model_choices(
    engine_mode: EngineMode,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    discovered_agy: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    match engine_mode {
        EngineMode::AgySolo => {
            push_unique(&mut out, &agy_lead_cfg.model);
            for m in discovered_agy {
                push_unique(&mut out, m);
            }
            for m in [
                "gemini-helium",
                "gemini-neon",
                "gemini-carbon",
                "gemini-hydrogen",
            ] {
                push_unique(&mut out, m);
            }
        }
        _ => {
            if !codex_cfg.model.to_ascii_lowercase().starts_with("gemini-") {
                push_unique(&mut out, &codex_cfg.model);
            }
            for m in [
                "gpt-6.1-terra",
                "gpt-6.2-sol",
                "gpt-5.4",
                "gpt-5.3-codex",
                "gpt-5.2-codex",
                "gpt-5.1-codex",
                "gpt-5-codex",
                "gpt-5",
                "o3",
                "o4-mini",
            ] {
                push_unique(&mut out, m);
            }
        }
    }
    out
}

fn dev_model_choices(agy_cfg: &AgyConfig, discovered_agy: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    push_unique(&mut out, &agy_cfg.model);
    for m in discovered_agy {
        push_unique(&mut out, m);
    }
    for m in [
        "gemini-helium",
        "gemini-neon",
        "gemini-carbon",
        "gemini-hydrogen",
    ] {
        push_unique(&mut out, m);
    }
    out
}

fn build_hint_context(
    worktree: &Path,
    engine_mode: EngineMode,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    discovered_agy: &[String],
) -> HintContext {
    let (skills, _) = discover_skills(worktree);
    HintContext {
        skill_ids: skills.into_iter().map(|s| s.id).collect(),
        lead_models: lead_model_choices(engine_mode, codex_cfg, agy_lead_cfg, discovered_agy),
        dev_models: dev_model_choices(agy_cfg, discovered_agy),
    }
}

/// Pref key for the Lead model slot of an engine mode (`agy` for AGY-Solo, otherwise `codex`).
fn lead_pref_key(engine_mode: EngineMode) -> &'static str {
    match engine_mode {
        EngineMode::AgySolo => "agy",
        _ => "codex",
    }
}

/// Resolves the saved Lead model for the active engine: the per-provider entry first, then the
/// legacy shared `lead_model` only if its family matches the active provider.
fn saved_lead_model_for(prefs: &EnginePreferences, engine_mode: EngineMode) -> Option<String> {
    let key = lead_pref_key(engine_mode);
    prefs.lead_models.get(key).cloned().or_else(|| {
        prefs
            .lead_model
            .clone()
            .filter(|m| is_openai_model_id(m) == (key == "codex"))
    })
}

/// True for OpenAI / ChatGPT model ids (`gpt-*`, `o3`, `o4-*`, `codex-*`) that only Codex can run.
fn is_openai_model_id(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("gpt-")
        || m.starts_with("codex-")
        || m == "o3"
        || m.starts_with("o3-")
        || m.starts_with("o4-")
        || m == "o1"
}

fn apply_lead_model(
    engine_mode: EngineMode,
    codex_cfg: &mut CodexConfig,
    agy_lead_cfg: &mut AgyLeadConfig,
    prefs: &mut EnginePreferences,
    state_dir: &Path,
    model: &str,
    effort: Option<&str>,
) {
    match engine_mode {
        EngineMode::AgySolo => {
            agy_lead_cfg.model = model.to_string();
            if let Some(e) = effort.and_then(parse_lead_effort) {
                agy_lead_cfg.effort = e.to_string();
                prefs.lead_effort = Some(e.to_string());
            }
        }
        _ => {
            codex_cfg.model = model.to_string();
            if let Some(e) = effort.and_then(parse_lead_effort) {
                codex_cfg.reasoning_effort = e.to_string();
                prefs.lead_effort = Some(e.to_string());
            }
        }
    }
    prefs.lead_model = Some(model.to_string());
    prefs
        .lead_models
        .insert(lead_pref_key(engine_mode).to_string(), model.to_string());
    let _ = prefs.save(state_dir);
}

fn apply_dev_model(
    agy_cfg: &mut AgyConfig,
    prefs: &mut EnginePreferences,
    state_dir: &Path,
    model: &str,
    effort: Option<&str>,
) {
    agy_cfg.model = model.to_string();
    prefs.dev_model = Some(model.to_string());
    if let Some(e) = effort.and_then(parse_dev_effort) {
        agy_cfg.effort = e.to_string();
        prefs.dev_effort = Some(e.to_string());
    }
    let _ = prefs.save(state_dir);
}

fn prompt_raw_choice(label: &str) -> String {
    print!("  {label}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    line.trim().to_string()
}

fn pick_model_interactively(
    title: &str,
    current: &str,
    choices: &[String],
    ui: Ui,
) -> Option<String> {
    let mut rows: Vec<(String, String, String)> = choices
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let tag = if m == current {
                format!("{m}  (active)")
            } else {
                m.clone()
            };
            ((i + 1).to_string(), format!("Option {}", i + 1), tag)
        })
        .collect();
    rows.push((
        "c".to_string(),
        "Custom model ID".to_string(),
        "Type any exact model ID supported by your CLI".to_string(),
    ));
    ui.settings_card(
        title,
        &rows,
        "Enter number, 'c' for custom ID, or Enter to keep current.",
    );
    let sel = prompt_raw_choice("Select model: ");
    if sel.is_empty() || matches!(sel.to_ascii_lowercase().as_str(), "b" | "q" | "cancel") {
        return None;
    }
    if sel.eq_ignore_ascii_case("c") {
        let custom = prompt_raw_choice("Type exact model ID: ");
        if custom.is_empty() || custom.contains(char::is_whitespace) {
            println!("  {} invalid or empty model ID.", ui.amber("!"));
            return None;
        }
        return Some(custom);
    }
    if let Ok(idx) = sel.parse::<usize>()
        && idx >= 1
        && idx <= choices.len()
    {
        return Some(choices[idx - 1].clone());
    }
    // Also allow typing the model ID directly without pressing 'c' first!
    if !sel.contains(char::is_whitespace) && sel.len() >= 3 {
        return Some(sel);
    }
    None
}

fn pick_effort_interactively(
    title: &str,
    current: &str,
    levels: &[&str],
    ui: Ui,
) -> Option<String> {
    let rows: Vec<(String, String, String)> = levels
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let note = match *l {
                "xhigh" => "  (slower · more quota)",
                "max" => "  (slowest · highest quota)",
                _ => "",
            };
            let val = if *l == current {
                format!("{l}  (active){note}")
            } else {
                format!("{l}{note}")
            };
            ((i + 1).to_string(), "Effort".to_string(), val)
        })
        .collect();
    ui.settings_card(title, &rows, "Enter number or press Enter to keep current.");
    let sel = prompt_raw_choice("Select effort: ");
    if sel.is_empty() {
        return None;
    }
    if let Ok(idx) = sel.parse::<usize>()
        && idx >= 1
        && idx <= levels.len()
    {
        return Some(levels[idx - 1].to_string());
    }
    levels
        .iter()
        .find(|l| l.eq_ignore_ascii_case(&sel))
        .map(|l| (*l).to_string())
}

#[allow(clippy::too_many_arguments)]
fn run_model_menu(
    engine_mode: EngineMode,
    codex_cfg: &mut CodexConfig,
    agy_lead_cfg: &mut AgyLeadConfig,
    agy_cfg: &mut AgyConfig,
    discovered_agy: &[String],
    prefs: &mut EnginePreferences,
    state_dir: &Path,
    ui: Ui,
) {
    loop {
        let (lead_model, lead_effort) = match engine_mode {
            EngineMode::AgySolo => (agy_lead_cfg.model.clone(), agy_lead_cfg.effort.clone()),
            _ => (codex_cfg.model.clone(), codex_cfg.reasoning_effort.clone()),
        };
        let rows = vec![
            (
                "1".to_string(),
                "Lead model".to_string(),
                lead_model.clone(),
            ),
            (
                "2".to_string(),
                "Lead effort".to_string(),
                lead_effort.clone(),
            ),
            (
                "3".to_string(),
                "Dev model".to_string(),
                agy_cfg.model.clone(),
            ),
            (
                "4".to_string(),
                "Dev effort".to_string(),
                agy_cfg.effort.clone(),
            ),
        ];
        ui.settings_card(
            "MODEL CUSTOMIZATION",
            &rows,
            "Pick [1-4] to customize & save, or press Enter to return.",
        );
        let choice = prompt_raw_choice("Choice [1-4, Enter=done]: ");
        match choice.as_str() {
            "1" => {
                let choices =
                    lead_model_choices(engine_mode, codex_cfg, agy_lead_cfg, discovered_agy);
                if let Some(m) =
                    pick_model_interactively("SELECT LEAD MODEL", &lead_model, &choices, ui)
                {
                    apply_lead_model(
                        engine_mode,
                        codex_cfg,
                        agy_lead_cfg,
                        prefs,
                        state_dir,
                        &m,
                        None,
                    );
                    ui.step_rust("LEAD MODEL", &format!("saved '{m}'"), true);
                }
            }
            "2" => {
                if let Some(e) = pick_effort_interactively(
                    "SELECT LEAD EFFORT",
                    &lead_effort,
                    &["none", "low", "medium", "high", "xhigh", "max"],
                    ui,
                ) {
                    match engine_mode {
                        EngineMode::AgySolo => agy_lead_cfg.effort = e.clone(),
                        _ => codex_cfg.reasoning_effort = e.clone(),
                    }
                    prefs.lead_effort = Some(e.clone());
                    let _ = prefs.save(state_dir);
                    ui.step_rust("LEAD EFFORT", &format!("saved '{e}'"), true);
                }
            }
            "3" => {
                let choices = dev_model_choices(agy_cfg, discovered_agy);
                if let Some(m) =
                    pick_model_interactively("SELECT AGY DEV MODEL", &agy_cfg.model, &choices, ui)
                {
                    apply_dev_model(agy_cfg, prefs, state_dir, &m, None);
                    ui.step_rust("DEV MODEL", &format!("saved '{m}'"), true);
                }
            }
            "4" => {
                if let Some(e) = pick_effort_interactively(
                    "SELECT AGY DEV EFFORT",
                    &agy_cfg.effort,
                    &["none", "low", "medium", "high", "xhigh", "max"],
                    ui,
                ) {
                    agy_cfg.effort = e.clone();
                    prefs.dev_effort = Some(e.clone());
                    let _ = prefs.save(state_dir);
                    ui.step_rust("DEV EFFORT", &format!("saved '{e}'"), true);
                }
            }
            _ => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn config_rows(
    engine_mode: EngineMode,
    lead_provider: LeadProvider,
    dev_provider: DevProvider,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    active_skill: Option<&SkillPack>,
    default_rounds: u32,
    subagent_timeout_secs: u64,
    max_parallel_subagents: usize,
    approval_policy: ApprovalPolicy,
    session_access: SessionAccess,
    commit_accepted: bool,
    show_quota: bool,
    qa_gate: bool,
    parallel_checks: bool,
    fail_fast: bool,
    live: bool,
) -> Vec<(String, String, String)> {
    let (lead_model, lead_effort) = match engine_mode {
        EngineMode::AgySolo => (agy_lead_cfg.model.as_str(), agy_lead_cfg.effort.as_str()),
        _ => (
            codex_cfg.model.as_str(),
            codex_cfg.reasoning_effort.as_str(),
        ),
    };
    vec![
        (
            "—".to_string(),
            "Engine & Models".to_string(),
            String::new(),
        ),
        (
            "1".to_string(),
            "Engine mode".to_string(),
            engine_pill_label(engine_mode, lead_provider, dev_provider),
        ),
        (
            "2".to_string(),
            "Lead model".to_string(),
            lead_model.to_string(),
        ),
        (
            "3".to_string(),
            "Lead effort".to_string(),
            lead_effort.to_string(),
        ),
        (
            "4".to_string(),
            "Dev model".to_string(),
            agy_cfg.model.clone(),
        ),
        (
            "5".to_string(),
            "Dev effort".to_string(),
            agy_cfg.effort.clone(),
        ),
        (
            "—".to_string(),
            "Workflow & Debate".to_string(),
            String::new(),
        ),
        (
            "6".to_string(),
            "Skill pack".to_string(),
            active_skill
                .map(|s| s.id.clone())
                .unwrap_or_else(|| "none".to_string()),
        ),
        (
            "7".to_string(),
            "Debate rounds".to_string(),
            format!("{default_rounds} (1-5)"),
        ),
        (
            "15".to_string(),
            "Agent timeout".to_string(),
            format!("{subagent_timeout_secs}s (30-900)"),
        ),
        (
            "16".to_string(),
            "Parallel waves".to_string(),
            format!("{max_parallel_subagents} at a time (1-6)"),
        ),
        (
            "—".to_string(),
            "Checks & Safety".to_string(),
            String::new(),
        ),
        (
            "8".to_string(),
            "Approvals".to_string(),
            approval_label(approval_policy).to_string(),
        ),
        (
            "17".to_string(),
            "Session access".to_string(),
            format!("{} (--sandbox ON)", session_access.as_str()),
        ),
        (
            "9".to_string(),
            "Local commit".to_string(),
            on_off(commit_accepted).to_string(),
        ),
        (
            "10".to_string(),
            "Auto quota".to_string(),
            on_off(show_quota).to_string(),
        ),
        (
            "11".to_string(),
            "QA gate".to_string(),
            on_off(qa_gate).to_string(),
        ),
        (
            "12".to_string(),
            "Parallel checks".to_string(),
            on_off(parallel_checks).to_string(),
        ),
        (
            "13".to_string(),
            "Fail-fast".to_string(),
            on_off(fail_fast).to_string(),
        ),
        (
            "14".to_string(),
            "Exec mode".to_string(),
            if live { "LIVE (default)" } else { "DRY RUN" }.to_string(),
        ),
    ]
}

#[allow(clippy::too_many_arguments)]
fn print_config_summary(
    engine_mode: EngineMode,
    lead_provider: LeadProvider,
    dev_provider: DevProvider,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    active_skill: Option<&SkillPack>,
    default_rounds: u32,
    subagent_timeout_secs: u64,
    max_parallel_subagents: usize,
    approval_policy: ApprovalPolicy,
    session_access: SessionAccess,
    commit_accepted: bool,
    show_quota: bool,
    qa_gate: bool,
    parallel_checks: bool,
    fail_fast: bool,
    live: bool,
    ui: Ui,
) {
    let rows = config_rows(
        engine_mode,
        lead_provider,
        dev_provider,
        codex_cfg,
        agy_lead_cfg,
        agy_cfg,
        active_skill,
        default_rounds,
        subagent_timeout_secs,
        max_parallel_subagents,
        approval_policy,
        session_access,
        commit_accepted,
        show_quota,
        qa_gate,
        parallel_checks,
        fail_fast,
        live,
    );
    ui.settings_card(
        "QTR CONFIGURATION",
        &rows,
        "Saved to <state_dir>/preferences.toml. Use /model, /engine, /skill, or /config reset.",
    );
}

#[allow(clippy::too_many_arguments)]
fn run_config_menu(
    worktree: &Path,
    state_dir: &Path,
    codex_probe: &crate::process::CliProbe,
    agy_probe: &crate::process::CliProbe,
    detected_clis: &[DetectedCli],
    discovered_agy: &[String],
    engine_mode: &mut EngineMode,
    lead_provider: &mut LeadProvider,
    dev_provider: &mut DevProvider,
    codex_cfg: &mut CodexConfig,
    agy_lead_cfg: &mut AgyLeadConfig,
    agy_cfg: &mut AgyConfig,
    active_skill: &mut Option<SkillPack>,
    default_rounds: &mut u32,
    subagent_timeout_secs: &mut u64,
    max_parallel_subagents: &mut usize,
    approval_policy: &mut ApprovalPolicy,
    session_access: &mut SessionAccess,
    commit_accepted: &mut bool,
    show_quota: &mut bool,
    qa_gate: &mut bool,
    parallel_checks: &mut bool,
    fail_fast: &mut bool,
    live: &mut bool,
    prefs: &mut EnginePreferences,
    ui: Ui,
) {
    loop {
        let rows = config_rows(
            *engine_mode,
            *lead_provider,
            *dev_provider,
            codex_cfg,
            agy_lead_cfg,
            agy_cfg,
            active_skill.as_ref(),
            *default_rounds,
            *subagent_timeout_secs,
            *max_parallel_subagents,
            *approval_policy,
            *session_access,
            *commit_accepted,
            *show_quota,
            *qa_gate,
            *parallel_checks,
            *fail_fast,
            *live,
        );
        ui.settings_card(
            "QTR CUSTOMIZE SETTINGS",
            &rows,
            "Pick [1-17] to edit (auto-saved), 'r' reset prefs, or Enter when done.",
        );
        let choice = prompt_raw_choice("Setting [1-17, r=reset, Enter=done]: ");
        match choice.as_str() {
            "1" => {
                let (m, lp, dp) = pick_engine_interactively(
                    codex_probe,
                    agy_probe,
                    detected_clis,
                    state_dir,
                    prefs,
                    ui,
                );
                *engine_mode = m;
                *lead_provider = lp;
                *dev_provider = dp;
            }
            "2" => {
                let current = match *engine_mode {
                    EngineMode::AgySolo => agy_lead_cfg.model.clone(),
                    _ => codex_cfg.model.clone(),
                };
                let choices =
                    lead_model_choices(*engine_mode, codex_cfg, agy_lead_cfg, discovered_agy);
                if let Some(m) =
                    pick_model_interactively("SELECT LEAD MODEL", &current, &choices, ui)
                {
                    apply_lead_model(
                        *engine_mode,
                        codex_cfg,
                        agy_lead_cfg,
                        prefs,
                        state_dir,
                        &m,
                        None,
                    );
                }
            }
            "3" => {
                let current = match *engine_mode {
                    EngineMode::AgySolo => agy_lead_cfg.effort.clone(),
                    _ => codex_cfg.reasoning_effort.clone(),
                };
                if let Some(e) = pick_effort_interactively(
                    "SELECT LEAD EFFORT",
                    &current,
                    &["none", "low", "medium", "high", "xhigh", "max"],
                    ui,
                ) {
                    match *engine_mode {
                        EngineMode::AgySolo => agy_lead_cfg.effort = e.clone(),
                        _ => codex_cfg.reasoning_effort = e.clone(),
                    }
                    prefs.lead_effort = Some(e);
                    let _ = prefs.save(state_dir);
                }
            }
            "4" => {
                let choices = dev_model_choices(agy_cfg, discovered_agy);
                if let Some(m) =
                    pick_model_interactively("SELECT AGY DEV MODEL", &agy_cfg.model, &choices, ui)
                {
                    apply_dev_model(agy_cfg, prefs, state_dir, &m, None);
                }
            }
            "5" => {
                if let Some(e) = pick_effort_interactively(
                    "SELECT AGY DEV EFFORT",
                    &agy_cfg.effort,
                    &["none", "low", "medium", "high", "xhigh", "max"],
                    ui,
                ) {
                    agy_cfg.effort = e.clone();
                    prefs.dev_effort = Some(e);
                    let _ = prefs.save(state_dir);
                }
            }
            "6" => {
                let (skills, _) = discover_skills(worktree);
                let mut srows: Vec<(String, String, String)> = vec![(
                    "0".to_string(),
                    "none".to_string(),
                    "Detach active skill pack".to_string(),
                )];
                for (i, s) in skills.iter().enumerate() {
                    srows.push(((i + 1).to_string(), s.id.clone(), s.description.clone()));
                }
                ui.settings_card(
                    "SELECT SKILL PACK",
                    &srows,
                    "Enter number or Enter to cancel.",
                );
                let sel = prompt_raw_choice("Skill: ");
                if sel == "0" {
                    *active_skill = None;
                    prefs.active_skill = None;
                    let _ = prefs.save(state_dir);
                } else if let Ok(idx) = sel.parse::<usize>()
                    && idx >= 1
                    && idx <= skills.len()
                {
                    let picked = skills[idx - 1].clone();
                    prefs.active_skill = Some(picked.id.clone());
                    let _ = prefs.save(state_dir);
                    *active_skill = Some(picked);
                }
            }
            "7" => {
                let sel = prompt_raw_choice(&format!("Debate rounds [1-{MAX_DEBATE_ROUNDS}]: "));
                if let Ok(r) = sel.parse::<u32>()
                    && (1..=MAX_DEBATE_ROUNDS).contains(&r)
                {
                    *default_rounds = r;
                    prefs.default_rounds = Some(r);
                    let _ = prefs.save(state_dir);
                }
            }
            "8" => {
                *approval_policy = match *approval_policy {
                    ApprovalPolicy::Ask => ApprovalPolicy::Codex,
                    ApprovalPolicy::Codex => ApprovalPolicy::Deny,
                    ApprovalPolicy::Deny => ApprovalPolicy::Ask,
                };
                prefs.approval_policy = Some(approval_label(*approval_policy).to_string());
                let _ = prefs.save(state_dir);
            }
            "9" => {
                *commit_accepted = !*commit_accepted;
                prefs.commit_accepted = Some(*commit_accepted);
                let _ = prefs.save(state_dir);
            }
            "10" => {
                *show_quota = !*show_quota;
                prefs.show_quota = Some(*show_quota);
                let _ = prefs.save(state_dir);
            }
            "11" => {
                *qa_gate = !*qa_gate;
                prefs.qa_gate = Some(*qa_gate);
                let _ = prefs.save(state_dir);
            }
            "12" => {
                *parallel_checks = !*parallel_checks;
                prefs.parallel_checks = Some(*parallel_checks);
                let _ = prefs.save(state_dir);
            }
            "13" => {
                *fail_fast = !*fail_fast;
                prefs.fail_fast = Some(*fail_fast);
                let _ = prefs.save(state_dir);
            }
            "14" => {
                *live = !*live;
            }
            "15" => {
                let sel = prompt_raw_choice("Sub-agent timeout in seconds [30-900]: ");
                if let Ok(secs) = sel.parse::<u64>()
                    && (30..=900).contains(&secs)
                {
                    *subagent_timeout_secs = secs;
                    prefs.subagent_timeout_secs = Some(secs);
                    let _ = prefs.save(state_dir);
                }
            }
            "16" => {
                let sel =
                    prompt_raw_choice(&format!("Max parallel sub-agents [1-{MAX_SUBAGENTS}]: "));
                if let Ok(n) = sel.parse::<usize>()
                    && (1..=MAX_SUBAGENTS).contains(&n)
                {
                    *max_parallel_subagents = n;
                    prefs.max_parallel_subagents = Some(n);
                    let _ = prefs.save(state_dir);
                }
            }
            "17" => {
                handle_access_command(session_access, prefs, state_dir, "", false, ui);
            }
            "r" | "R" => {
                let _ = EnginePreferences::clear(state_dir);
                *prefs = EnginePreferences::default();
                *session_access = SessionAccess::ReadOnly;
                if *engine_mode == EngineMode::AgySolo {
                    *lead_provider = LeadProvider::Agy;
                    *dev_provider = DevProvider::Agy;
                } else {
                    *lead_provider = LeadProvider::Codex;
                    *dev_provider = DevProvider::Agy;
                }
                codex_cfg.model = CodexConfig::default().model;
                codex_cfg.reasoning_effort = CodexConfig::default().reasoning_effort;
                agy_lead_cfg.model = AgyLeadConfig::default().model;
                agy_lead_cfg.effort = AgyLeadConfig::default().effort;
                agy_cfg.model = AgyConfig::default().model;
                agy_cfg.effort = AgyConfig::default().effort;
                *default_rounds = 3;
                *subagent_timeout_secs = DEFAULT_SUBAGENT_TIMEOUT_SECS;
                *max_parallel_subagents = DEFAULT_MAX_PARALLEL_SUBAGENTS;
                *approval_policy = ApprovalPolicy::Ask;
                *commit_accepted = false;
                *show_quota = false;
                *qa_gate = false;
                *parallel_checks = false;
                *fail_fast = false;
                *active_skill = None;
                ui.step_rust("CONFIG", "preferences reset to defaults", true);
            }
            _ => break,
        }
    }
}

fn handle_memory_reset(repo_memory: &mut RepoMemory, state_dir: &Path, arg_rest: &str, ui: Ui) {
    let msg_count = repo_memory.turn_count();
    let digest_count = repo_memory.digest_count();
    let path = RepoMemory::file_path(state_dir);
    if msg_count == 0 && digest_count == 0 && !path.exists() {
        ui.step_rust(
            "MEMORY",
            "saved repo memory is already empty (repo files, git & saved prefs untouched)",
            true,
        );
        return;
    }

    let force = matches!(
        arg_rest.to_ascii_lowercase().as_str(),
        "yes" | "y" | "force"
    );
    let proceed = if force || !io::stdin().is_terminal() {
        true
    } else {
        ui.notice_card(
            "CONFIRM /reset — FORGET REPO MEMORY",
            &[
                format!(
                    "Deletes: {msg_count} saved turn(s) & {digest_count} rolling digest item(s) in `{}` so the AI forgets prior sessions.",
                    path.display()
                ),
                "Safe (untouched): your code files, Git commits, roadmap.toml, checkpoints, and preferences.toml."
                    .to_string(),
                "Tip: normal /quit keeps memory automatically; only /reset forgets it.".to_string(),
            ],
            Tone::Info,
        );
        ask_owner_yes_no("Clear saved repo memory permanently? [y/N]: ")
    };

    if proceed {
        match repo_memory.clear_on_disk(state_dir) {
            Ok(cleared) => ui.step_rust(
                "MEMORY",
                &format!(
                    "cleared {cleared} saved turn(s) & deleted memory.json (repo files, git & prefs untouched)"
                ),
                true,
            ),
            Err(e) => println!("  {} {}", ui.red("✕"), e),
        }
    } else {
        ui.step_rust("MEMORY", "cancelled — saved repo memory kept", true);
    }
}

fn handle_memory_command(repo_memory: &mut RepoMemory, state_dir: &Path, arg_rest: &str, ui: Ui) {
    let mut parts = arg_rest.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_ascii_lowercase();
    let query = parts.next().map(str::trim).unwrap_or("");

    match sub.as_str() {
        "clear" | "reset" => handle_memory_reset(repo_memory, state_dir, query, ui),
        "search" | "find" | "recall" => {
            if query.is_empty() {
                println!(
                    "  {} usage: /memory search <keyword or topic>",
                    ui.muted("memory:")
                );
                return;
            }
            let hits = repo_memory.search(query, 5);
            if hits.is_empty() {
                ui.step_rust("MEMORY", &format!("no BM25 matches for '{query}'"), false);
            } else {
                let lines: Vec<String> = hits
                    .iter()
                    .map(|h| {
                        format!(
                            "[#{} · score {:.2} · {} · {}] {}",
                            h.turn.id,
                            h.score,
                            h.turn.speaker,
                            h.turn.kind.tag(),
                            h.turn.digest
                        )
                    })
                    .collect();
                ui.notice_card(
                    &format!("QTR MEMORY · BM25 RECALL FOR '{query}'"),
                    &lines,
                    Tone::Info,
                );
            }
        }
        _ => {
            let path = RepoMemory::file_path(state_dir);
            let bytes = RepoMemory::disk_size_bytes(state_dir);
            let mut lines = vec![
                format!("Store:   {} ({bytes} bytes, mode 0600)", path.display()),
                format!(
                    "Saved:   {} turn(s) · {} compressed digest bullet(s)",
                    repo_memory.turn_count(),
                    repo_memory.digest_count()
                ),
                format!(
                    "Engine:  3-Tier Local Rust (Hot Window=4 + BM25 Top-3 + Rolling Digest · strict cap ~{} tok/prompt, 0 extra LLM calls)",
                    RepoMemory::approx_prompt_tokens()
                ),
            ];
            if repo_memory.turns.is_empty() {
                lines.push(
                    "Status:  empty — chat or run /discuss and QTR will remember across restarts."
                        .to_string(),
                );
            } else {
                lines.push("Recent highlights:".to_string());
                for t in repo_memory.turns.iter().rev().take(5).rev() {
                    lines.push(format!(
                        "  #{} [{} · {}] {}",
                        t.id,
                        t.speaker,
                        t.kind.tag(),
                        t.digest
                    ));
                }
            }
            lines.push("Commands: /memory search <topic>  |  /reset (forget memory)".to_string());
            ui.notice_card("QTR REPO MEMORY · TIERED BM25", &lines, Tone::Info);
        }
    }
}

fn handle_access_command(
    current: &mut SessionAccess,
    prefs: &mut EnginePreferences,
    state_dir: &Path,
    arg_rest: &str,
    from_readonly_alias: bool,
    ui: Ui,
) {
    let mut tokens = arg_rest.split_whitespace();
    let first = tokens.next().unwrap_or("").to_ascii_lowercase();
    let second = tokens.next().unwrap_or("").to_ascii_lowercase();
    let explicit_confirm = matches!(second.as_str(), "yes" | "y" | "confirm")
        || matches!(first.as_str(), "yes" | "confirm");

    let target: SessionAccess = if first.is_empty() {
        if !io::stdin().is_terminal() {
            println!(
                "  {} access={}  (usage: /access read-only | /access edit yes | /access auto yes | /access full yes)",
                ui.muted("session:"),
                ui.codex(current.as_str())
            );
            return;
        }
        let rows = [
            (
                "1".to_string(),
                format!(
                    "read-only{}",
                    if *current == SessionAccess::ReadOnly {
                        " (active)"
                    } else {
                        ""
                    }
                ),
                SessionAccess::ReadOnly.description().to_string(),
            ),
            (
                "2".to_string(),
                format!(
                    "edit{}",
                    if *current == SessionAccess::Edit {
                        " (active)"
                    } else {
                        ""
                    }
                ),
                SessionAccess::Edit.description().to_string(),
            ),
            (
                "3".to_string(),
                format!(
                    "auto{}",
                    if *current == SessionAccess::Auto {
                        " (active)"
                    } else {
                        ""
                    }
                ),
                SessionAccess::Auto.description().to_string(),
            ),
            (
                "4".to_string(),
                format!(
                    "full{}",
                    if *current == SessionAccess::Full {
                        " (active)"
                    } else {
                        ""
                    }
                ),
                SessionAccess::Full.description().to_string(),
            ),
        ];
        ui.settings_card(
            "SESSION ACCESS MODE · QT LabX",
            &rows,
            "Choose read-only (safest), edit/auto, or full Lead-delegated mode (session-only; confirms).",
        );
        let choice = prompt_raw_choice("Access [1-4, Enter=keep current]: ");
        match choice.as_str() {
            "1" | "read-only" | "readonly" | "ro" => SessionAccess::ReadOnly,
            "2" | "edit" | "write" => SessionAccess::Edit,
            "3" | "auto" => SessionAccess::Auto,
            "4" | "full" | "lead-full" => SessionAccess::Full,
            "" => {
                ui.step_rust("ACCESS", &format!("kept '{}' mode", current.as_str()), true);
                return;
            }
            other => {
                println!(
                    "  {} invalid choice '{other}' (expected 1, 2, 3, or 4)",
                    ui.amber("!")
                );
                return;
            }
        }
    } else if from_readonly_alias {
        match first.as_str() {
            "on" | "true" | "1" | "enable" | "lock" | "read-only" | "readonly" => {
                SessionAccess::ReadOnly
            }
            "off" | "false" | "0" | "disable" | "unlock" | "edit" | "write" => SessionAccess::Edit,
            "auto" => SessionAccess::Auto,
            "full" => SessionAccess::Full,
            other => {
                println!(
                    "  {} unknown option '{other}' (use `/readonly on|off|auto|full` or `/access read-only|edit|auto|full`)",
                    ui.amber("!")
                );
                return;
            }
        }
    } else {
        match SessionAccess::parse_str(&first) {
            Ok(m) => m,
            Err(e) => {
                println!("  {} {}", ui.red("✕"), e);
                return;
            }
        }
    };

    if target == *current {
        ui.step_rust(
            "ACCESS",
            &format!("already in '{}' mode (--sandbox ON)", current.as_str()),
            true,
        );
        return;
    }

    // Locking back to strict read-only is always safe and needs no scary warning.
    if target == SessionAccess::ReadOnly {
        *current = SessionAccess::ReadOnly;
        prefs.session_access = Some(SessionAccess::ReadOnly);
        let _ = prefs.save(state_dir);
        ui.step_rust(
            "ACCESS",
            "locked to 'read-only' (--mode plan --sandbox · saved)",
            true,
        );
        return;
    }

    // Escalating to `edit`, `auto`, or `full` ALWAYS requires explicit confirmation.
    let details = match target {
        SessionAccess::Edit => vec![
            "Grants:    AGY sub-agents run with `--mode accept-edits --sandbox` (can create/edit repo files)."
                .to_string(),
            "Protected: `--sandbox` stays ON, Lead stays read-only, no Bash, no `git commit`, no `git push`, no secrets."
                .to_string(),
            "Lock back: run `/access read-only` or `/readonly on` anytime.".to_string(),
        ],
        SessionAccess::Auto => vec![
            "Grants:    AGY sub-agents run with `--mode auto --sandbox` (can create/edit repo files AND run local test/build commands)."
                .to_string(),
            "Protected: `--sandbox` stays ON, Lead stays read-only, no `git commit`, no `git push`, no `--dangerously-*` / `--yolo`, no secrets."
                .to_string(),
            "Lock back: run `/access read-only` or `/readonly on` anytime.".to_string(),
        ],
        SessionAccess::Full => vec![
            "Delegates: Lead can auto-approve repo-detected dev service starts/stops (`/dev`), bounded `--mode auto --sandbox` sub-agent retries, and sub-agent technical clarifications without `[y/N]` prompts."
                .to_string(),
            "Hard-lock: `--sandbox` ALWAYS stays ON, only detected repo argv services can run, ZERO `git push`, `git reset --hard`, `--dangerously-*`, `--yolo`, global edits, or secrets."
                .to_string(),
            "Session:   SESSION-ONLY — never saved to `preferences.toml`; automatically locks back when you exit `qtr` (or run `/readonly on` anytime)."
                .to_string(),
        ],
        SessionAccess::ReadOnly => unreachable!(),
    };

    let card_title = if target == SessionAccess::Full {
        "CONFIRM /access FULL — DELEGATE APPROVALS TO LEAD (SESSION-ONLY)".to_string()
    } else {
        format!(
            "CONFIRM /access {} — UNLOCK READ-ONLY",
            target.as_str().to_uppercase()
        )
    };
    ui.notice_card(&card_title, &details, Tone::Warn);

    let confirmed = if explicit_confirm {
        true
    } else if io::stdin().is_terminal() {
        let prompt_msg = if target == SessionAccess::Full {
            "Confirm delegating session approvals to Lead ('full', session-only, --sandbox ON)? [y/N]: "
                .to_string()
        } else {
            format!(
                "Confirm switching session access to '{}' (--sandbox stays ON)? [y/N]: ",
                target.as_str()
            )
        };
        ask_owner_yes_no(&prompt_msg)
    } else {
        ui.step_rust(
            "ACCESS",
            &format!(
                "confirmation required — run `/access {} yes` (or confirm interactively in terminal)",
                target.as_str()
            ),
            false,
        );
        return;
    };

    if confirmed {
        *current = target;
        if target == SessionAccess::Full {
            ui.step_rust(
                "ACCESS",
                "switched to 'full' (Lead-delegated · session-only · --mode auto --sandbox; run `/readonly on` to lock)",
                true,
            );
        } else {
            prefs.session_access = Some(target);
            let _ = prefs.save(state_dir);
            ui.step_rust(
                "ACCESS",
                &format!(
                    "switched to '{}' (--mode {} --sandbox · saved; run `/readonly on` to lock back)",
                    target.as_str(),
                    target.agy_subagent_mode()
                ),
                true,
            );
        }
    } else {
        ui.step_rust(
            "ACCESS",
            &format!("cancelled — staying in '{}' mode", current.as_str()),
            true,
        );
    }
}

fn handle_dev_command(
    mgr: &mut ServiceManager,
    repo_memory: &mut RepoMemory,
    state_dir: &Path,
    arg_rest: &str,
    lead_delegated: bool,
    ui: Ui,
) {
    mgr.refresh_catalog();
    let mut parts = arg_rest.split_whitespace();
    let sub = parts.next().unwrap_or("").to_ascii_lowercase();
    let name_arg = parts.next().unwrap_or("");
    let third_arg = parts.next().unwrap_or("");

    match sub.as_str() {
        "" | "status" | "list" | "ls" => {
            print_dev_status_card(mgr, ui);
        }
        "start" | "up" | "run" => {
            let explicit_yes = matches!(
                third_arg.to_ascii_lowercase().as_str(),
                "yes" | "y" | "confirm"
            );
            let target_name = if !name_arg.is_empty() {
                name_arg.to_string()
            } else if io::stdin().is_terminal() && !mgr.catalog().is_empty() {
                let rows: Vec<(String, String, String)> = mgr
                    .catalog()
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        (
                            (i + 1).to_string(),
                            s.name.clone(),
                            format!("`{}` in {}", s.command_display(), s.rel_cwd),
                        )
                    })
                    .collect();
                ui.settings_card(
                    "START BACKGROUND DEV SERVICE",
                    &rows,
                    "Pick service number (Enter to cancel).",
                );
                let sel = prompt_raw_choice(&format!("Service [1-{}]: ", mgr.catalog().len()));
                if let Ok(idx) = sel.parse::<usize>()
                    && idx >= 1
                    && idx <= mgr.catalog().len()
                {
                    mgr.catalog()[idx - 1].name.clone()
                } else {
                    ui.step_rust("DEV", "cancelled", true);
                    return;
                }
            } else {
                println!(
                    "  {} usage: /dev start <service>  (run `/dev` to list detected services)",
                    ui.muted("dev:")
                );
                return;
            };
            start_service_with_confirmation(
                mgr,
                repo_memory,
                state_dir,
                &target_name,
                explicit_yes,
                lead_delegated,
                ui,
            );
        }
        "stop" | "down" | "kill" | "close" => {
            let targets = if name_arg.is_empty() || name_arg.eq_ignore_ascii_case("all") {
                vec!["all".to_string()]
            } else {
                vec![name_arg.to_string()]
            };
            stop_services_from_request(mgr, repo_memory, state_dir, &targets, ui);
        }
        "logs" | "log" | "tail" => {
            if name_arg.is_empty() {
                println!("  {} usage: /dev logs <service> [lines]", ui.muted("dev:"));
                return;
            }
            let max_lines = third_arg.parse::<usize>().unwrap_or(40).clamp(5, 200);
            match mgr.tail_logs(name_arg, max_lines) {
                Ok((path, lines)) => {
                    let mut body = vec![format!("Log file: {}", path.display())];
                    if lines.is_empty() {
                        body.push("(no output recorded yet)".to_string());
                    } else {
                        body.extend(lines);
                    }
                    ui.notice_card(
                        &format!("DEV LOGS · {name_arg} (last {max_lines} lines)"),
                        &body,
                        Tone::Info,
                    );
                }
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        "popout" | "open" | "terminal" => {
            if name_arg.is_empty() {
                println!("  {} usage: /dev popout <service>", ui.muted("dev:"));
                return;
            }
            match mgr.popout_logs(name_arg) {
                Ok(msg) => ui.step_rust("DEV POPOUT", &msg, true),
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        other => {
            println!(
                "  {} unknown /dev subcommand '{other}' (use: /dev status | start <name> | logs <name> | popout <name> | stop [name|all])",
                ui.amber("!")
            );
        }
    }
}

fn print_dev_status_card(mgr: &mut ServiceManager, ui: Ui) {
    let statuses = mgr.statuses();
    let catalog = mgr.catalog().to_vec();
    if catalog.is_empty() && statuses.is_empty() {
        ui.notice_card(
            "QTR DEV SERVICES · NONE DETECTED",
            &[
                "No runnable `package.json` (dev/start:dev/serve/start), Flutter, or Cargo binary services were auto-detected in this repository."
                    .to_string(),
            ],
            Tone::Info,
        );
        return;
    }

    let mut rows: Vec<(String, String, String)> = Vec::new();
    for spec in &catalog {
        let live = statuses.iter().find(|s| s.name == spec.name);
        let detail = match live {
            Some(st) => match st.state {
                ServiceState::Running => {
                    let url_str = if st.detected_urls.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", st.detected_urls.join(", "))
                    };
                    format!(
                        "● RUNNING  pid={:?}  {}s{url_str}",
                        st.pid.unwrap_or(0),
                        st.uptime_secs
                    )
                }
                ServiceState::Exited(c) => {
                    format!("✕ CRASHED (exit {c:?}) · `/dev logs {}`", spec.name)
                }
                ServiceState::Stopped => {
                    format!(
                        "○ stopped · `{}` ({})",
                        spec.command_display(),
                        spec.rel_cwd
                    )
                }
            },
            None => format!("○ ready · `{}` ({})", spec.command_display(), spec.rel_cwd),
        };
        let badge = match live.map(|s| s.state) {
            Some(ServiceState::Running) => "●".to_string(),
            Some(ServiceState::Exited(_)) => "✕".to_string(),
            _ => "○".to_string(),
        };
        rows.push((badge, spec.name.clone(), detail));
    }

    ui.settings_card(
        "QTR BACKGROUND DEV SERVICES · QT LabX",
        &rows,
        "Commands: /dev start <name>  |  /dev logs <name>  |  /dev popout <name>  |  /dev stop [name|all]",
    );
}

fn start_service_with_confirmation(
    mgr: &mut ServiceManager,
    repo_memory: &mut RepoMemory,
    state_dir: &Path,
    name: &str,
    explicit_yes: bool,
    lead_delegated: bool,
    ui: Ui,
) {
    let Some(spec) = mgr.find_spec(name).cloned() else {
        let available: Vec<&str> = mgr.catalog().iter().map(|s| s.name.as_str()).collect();
        println!(
            "  {} unknown service '{}' (detected: {})",
            ui.red("✕"),
            name,
            if available.is_empty() {
                "none".to_string()
            } else {
                available.join(", ")
            }
        );
        return;
    };

    if let Some(st) = mgr.get_status(&spec.name)
        && st.state == ServiceState::Running
    {
        let urls = if st.detected_urls.is_empty() {
            "no URL detected yet".to_string()
        } else {
            st.detected_urls.join(", ")
        };
        ui.step_rust(
            "DEV",
            &format!(
                "'{}' is already RUNNING (pid={:?}, {urls}) — use `/dev logs {}` or `/dev stop {}`",
                spec.name,
                st.pid.unwrap_or(0),
                spec.name,
                spec.name
            ),
            true,
        );
        return;
    }

    if lead_delegated {
        ui.step_rust(
            "LEAD-APPROVED",
            &format!(
                "auto-starting '{}' (`{}` in `{}` · full access active; /readonly on to lock)",
                spec.name,
                spec.command_display(),
                spec.rel_cwd
            ),
            true,
        );
    } else {
        ui.notice_card(
            &format!("CONFIRM /dev START · {}", spec.name),
            &[
                format!("Command:   {} (in `{}`)", spec.command_display(), spec.rel_cwd),
                "Isolation: Dedicated process group / tree — non-blocking, auto-stopped on `/quit`."
                    .to_string(),
                format!(
                    "Logs:      streamed & secret-redacted to `<state_dir>/services/{}.log` (use `/dev logs {}` or `/dev popout {}`).",
                    spec.name, spec.name, spec.name
                ),
            ],
            Tone::Warn,
        );

        let confirmed = if explicit_yes {
            true
        } else if io::stdin().is_terminal() {
            ask_owner_yes_no(&format!(
                "Start background service '{}'? [y/N]: ",
                spec.name
            ))
        } else {
            ui.step_rust(
                "DEV",
                &format!(
                    "confirmation required — run `/dev start {} yes` (or confirm interactively in terminal)",
                    spec.name
                ),
                false,
            );
            return;
        };

        if !confirmed {
            ui.step_rust("DEV", &format!("cancelled starting '{}'", spec.name), true);
            return;
        }
    }

    ui.step_rust(
        "DEV",
        &format!(
            "starting '{}' in background (`{}`) & probing readiness…",
            spec.name,
            spec.command_display()
        ),
        true,
    );

    match mgr.start_service(&spec.name, None) {
        Ok(outcome) => match outcome.status.state {
            ServiceState::Running => {
                let urls = if outcome.status.detected_urls.is_empty() {
                    outcome.ready_probe.clone()
                } else {
                    outcome.status.detected_urls.join(", ")
                };
                ui.step_rust(
                    "DEV RUNNING",
                    &format!(
                        "{} (pid={:?}) · {urls} · `/dev logs {}` · `/dev popout {}` · `/dev stop {}`",
                        outcome.status.name,
                        outcome.status.pid.unwrap_or(0),
                        outcome.status.name,
                        outcome.status.name,
                        outcome.status.name
                    ),
                    true,
                );
                repo_memory.record_and_save(
                    state_dir,
                    "QTR-DEV",
                    MemoryKind::Verify,
                    &format!(
                        "Started background service '{}' (`{}`): RUNNING ({urls}).",
                        outcome.status.name, outcome.status.command
                    ),
                );
            }
            ServiceState::Exited(code) => {
                ui.step_rust(
                    "DEV CRASHED",
                    &format!("{} exited early (code {code:?})", outcome.status.name),
                    false,
                );
                if !outcome.recent_logs.is_empty() {
                    ui.notice_card(
                        &format!("CRASH LOGS · {}", outcome.status.name),
                        &outcome.recent_logs,
                        Tone::Err,
                    );
                }
                let tail = outcome.recent_logs.join(" | ");
                repo_memory.record_and_save(
                    state_dir,
                    "QTR-DEV",
                    MemoryKind::Verify,
                    &format!(
                        "Background service '{}' (`{}`) CRASHED (exit {code:?}). Tail: {tail}",
                        outcome.status.name, outcome.status.command
                    ),
                );
            }
            ServiceState::Stopped => {
                ui.step_rust(
                    "DEV",
                    &format!("{} stopped during startup", outcome.status.name),
                    false,
                );
            }
        },
        Err(e) => println!("  {} {}", ui.red("✕"), e),
    }
}

fn stop_services_from_request(
    mgr: &mut ServiceManager,
    repo_memory: &mut RepoMemory,
    state_dir: &Path,
    names: &[String],
    ui: Ui,
) {
    let stop_everything = names.is_empty() || names.iter().any(|n| n.eq_ignore_ascii_case("all"));
    if stop_everything {
        let stopped = mgr.stop_all();
        if stopped.is_empty() {
            ui.step_rust("DEV", "no background services are currently running", true);
        } else {
            let list = stopped.join(", ");
            ui.step_rust(
                "DEV STOPPED",
                &format!(
                    "stopped {} service(s): {list} (ports released)",
                    stopped.len()
                ),
                true,
            );
            repo_memory.record_and_save(
                state_dir,
                "QTR-DEV",
                MemoryKind::Verify,
                &format!("Stopped all background services: {list}."),
            );
        }
        return;
    }

    let mut stopped_any = Vec::new();
    for name in names {
        match mgr.stop_service(name) {
            Ok(true) => stopped_any.push(name.clone()),
            Ok(false) => ui.step_rust(
                "DEV",
                &format!("service '{name}' is not currently running"),
                true,
            ),
            Err(e) => println!("  {} {}", ui.red("✕"), e),
        }
    }
    if !stopped_any.is_empty() {
        let list = stopped_any.join(", ");
        ui.step_rust(
            "DEV STOPPED",
            &format!("stopped {list} (process group terminated)"),
            true,
        );
        repo_memory.record_and_save(
            state_dir,
            "QTR-DEV",
            MemoryKind::Verify,
            &format!("Stopped background service(s): {list}."),
        );
    }
}

fn handle_skills_dashboard(
    worktree: &Path,
    state_dir: &Path,
    prefs: &mut EnginePreferences,
    active_skill: &mut Option<SkillPack>,
    skill_mode: &mut SkillRoutingMode,
    ui: Ui,
) {
    loop {
        let (skills, warnings) = discover_skills(worktree);
        let enabled_count = skills
            .iter()
            .filter(|s| is_skill_enabled(&s.id, &prefs.disabled_skills))
            .count();

        let mut rows: Vec<(String, String, String)> = Vec::new();
        for (i, s) in skills.iter().enumerate() {
            let on = is_skill_enabled(&s.id, &prefs.disabled_skills);
            let pinned = active_skill.as_ref().is_some_and(|a| a.id == s.id);
            let state_tag = if pinned {
                "PIN"
            } else if on {
                "ON "
            } else {
                "OFF"
            };
            let label = format!("{state_tag} {} [{}]", s.id, s.source.tag());
            let desc = format!("{} (~{} tok)", s.description, s.approx_tokens());
            rows.push(((i + 1).to_string(), label, desc));
        }
        let footer = format!(
            "Mode: {} ({enabled_count}/{} enabled) · Type number=toggle ON/OFF · 'v <n>'=preview · 'm'=auto/manual · Enter=done",
            skill_mode.as_str(),
            skills.len()
        );
        ui.settings_card("QTR SKILL HUB · PROGRESSIVE ROUTING", &rows, &footer);
        for w in &warnings {
            println!("  {} {}", ui.amber("!"), ui.muted(w));
        }
        if !io::stdin().is_terminal() {
            println!(
                "  {}",
                ui.muted(
                    "Commands: /skill search <q> [--online] | /skill import | /skill install <src> | /skill enable|disable <id> | /skill show <id> | /skill mode auto|manual"
                )
            );
            return;
        }
        let raw = prompt_raw_choice("Skill Hub [1-N toggle, v <n>=view, m=mode, Enter=done]: ");
        if raw.is_empty() || matches!(raw.to_ascii_lowercase().as_str(), "q" | "done" | "exit") {
            break;
        }
        if raw.eq_ignore_ascii_case("m") {
            *skill_mode = match *skill_mode {
                SkillRoutingMode::Auto => SkillRoutingMode::Manual,
                SkillRoutingMode::Manual => SkillRoutingMode::Auto,
            };
            prefs.skill_mode = Some(skill_mode.as_str().to_string());
            let _ = prefs.save(state_dir);
            ui.step_rust(
                "SKILLS",
                &format!("routing mode set to '{}'", skill_mode.as_str()),
                true,
            );
            continue;
        }
        if let Some(rest) = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')) {
            if let Ok(idx) = rest.trim().parse::<usize>()
                && idx >= 1
                && idx <= skills.len()
            {
                print_skill_detail_card(&skills[idx - 1], &prefs.disabled_skills, ui);
            }
            continue;
        }
        if let Ok(idx) = raw.parse::<usize>()
            && idx >= 1
            && idx <= skills.len()
        {
            let target = &skills[idx - 1];
            toggle_skill_enabled(&target.id, prefs, active_skill, state_dir, ui);
        }
    }
}

fn toggle_skill_enabled(
    id: &str,
    prefs: &mut EnginePreferences,
    active_skill: &mut Option<SkillPack>,
    state_dir: &Path,
    ui: Ui,
) {
    if is_skill_enabled(id, &prefs.disabled_skills) {
        prefs.disabled_skills.push(id.to_string());
        if active_skill
            .as_ref()
            .is_some_and(|a| a.id.eq_ignore_ascii_case(id))
        {
            *active_skill = None;
            prefs.active_skill = None;
        }
        let _ = prefs.save(state_dir);
        ui.step_rust(
            "SKILL OFF",
            &format!("disabled '{id}' — Lead will NOT see or route it (saved)"),
            true,
        );
    } else {
        prefs
            .disabled_skills
            .retain(|d| !d.eq_ignore_ascii_case(id));
        let _ = prefs.save(state_dir);
        ui.step_rust(
            "SKILL ON",
            &format!("enabled '{id}' — Lead may route it to matching sub-agents (saved)"),
            true,
        );
    }
}

fn print_skill_detail_card(skill: &SkillPack, disabled: &[String], ui: Ui) {
    let status = if is_skill_enabled(&skill.id, disabled) {
        "ENABLED"
    } else {
        "DISABLED (hidden from Lead)"
    };
    let loc = skill
        .path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "embedded in qtr binary".to_string());
    let mut lines = vec![
        format!("ID:          {}  [{}]", skill.id, skill.source.tag()),
        format!("Status:      {status}"),
        format!(
            "Size:        {} bytes (~{} tokens)",
            skill.body.len(),
            skill.approx_tokens()
        ),
        format!("Location:    {loc}"),
        format!("Description: {}", skill.description),
        "---".to_string(),
    ];
    for l in skill.body.lines().take(40) {
        lines.push(l.to_string());
    }
    if skill.body.lines().count() > 40 {
        lines.push("… (truncated in preview)".to_string());
    }
    ui.notice_card(&format!("SKILL PREVIEW · {}", skill.id), &lines, Tone::Info);
}

#[allow(clippy::too_many_arguments)]
fn handle_skill_command(
    base_args: &CliArgs,
    worktree: &Path,
    branch: &str,
    state_dir: &Path,
    engine_mode: EngineMode,
    lead_provider: LeadProvider,
    dev_provider: DevProvider,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    claude_cfg: &GenericCliConfig,
    gemini_cfg: &GenericCliConfig,
    live: bool,
    default_rounds: u32,
    subagent_timeout_secs: u64,
    max_parallel_subagents: usize,
    approval_policy: ApprovalPolicy,
    session_access: SessionAccess,
    verify_snapshot: Option<&str>,
    prefs: &mut EnginePreferences,
    active_skill: &mut Option<SkillPack>,
    skill_mode: &mut SkillRoutingMode,
    repo_memory: &mut RepoMemory,
    arg_rest: &str,
    ui: Ui,
) {
    let _ = (branch, dev_provider);
    if arg_rest.is_empty() {
        let (all, _) = discover_skills(worktree);
        let en = all
            .iter()
            .filter(|s| is_skill_enabled(&s.id, &prefs.disabled_skills))
            .count();
        let pinned = active_skill
            .as_ref()
            .map(|s| format!("{} [{}]", s.id, s.source.tag()))
            .unwrap_or_else(|| "none (Lead auto-routes enabled skills)".to_string());
        ui.notice_card(
            "QTR SKILL STATUS",
            &[
                format!("Routing mode: {}  (change: /skill mode auto|manual)", skill_mode.as_str()),
                format!("Enabled pool: {en}/{} skills  (manage: /skills)", all.len()),
                format!("Pinned skill: {pinned}"),
                "Search:   /skill search rust  ·  /skill search --online security"
                    .to_string(),
                "Manage:   /skill import · /skill install <src> · /skill show <id> · /skill enable|disable <id>"
                    .to_string(),
            ],
            Tone::Info,
        );
        return;
    }

    let mut sp = arg_rest.splitn(2, char::is_whitespace);
    let sub = sp.next().unwrap_or("");
    let tail = sp.next().map(str::trim).unwrap_or("");

    match sub.to_ascii_lowercase().as_str() {
        "off" | "none" | "clear" => {
            *active_skill = None;
            prefs.active_skill = None;
            let _ = prefs.save(state_dir);
            ui.step_rust("SKILL", "unpinned active skill pack", true);
        }
        "mode" => match SkillRoutingMode::parse_str(tail) {
            Ok(m) => {
                *skill_mode = m;
                prefs.skill_mode = Some(m.as_str().to_string());
                let _ = prefs.save(state_dir);
                ui.step_rust(
                    "SKILL MODE",
                    &format!("set to '{}' (saved)", m.as_str()),
                    true,
                );
            }
            Err(e) => println!("  {} {}", ui.red("✕"), e),
        },
        "enable" | "on" => {
            if tail.is_empty() {
                println!("  {} usage: /skill enable <id>", ui.muted("skill:"));
                return;
            }
            match find_skill(worktree, tail) {
                Ok(s) => {
                    prefs
                        .disabled_skills
                        .retain(|d| !d.eq_ignore_ascii_case(&s.id));
                    let _ = prefs.save(state_dir);
                    ui.step_rust(
                        "SKILL ON",
                        &format!("enabled '{}' for Lead routing (saved)", s.id),
                        true,
                    );
                }
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        "disable" => {
            if tail.is_empty() {
                println!("  {} usage: /skill disable <id>", ui.muted("skill:"));
                return;
            }
            match find_skill(worktree, tail) {
                Ok(s) => {
                    if is_skill_enabled(&s.id, &prefs.disabled_skills) {
                        prefs.disabled_skills.push(s.id.clone());
                    }
                    if active_skill
                        .as_ref()
                        .is_some_and(|a| a.id.eq_ignore_ascii_case(&s.id))
                    {
                        *active_skill = None;
                        prefs.active_skill = None;
                    }
                    let _ = prefs.save(state_dir);
                    ui.step_rust(
                        "SKILL OFF",
                        &format!("disabled '{}' — hidden from Lead (saved)", s.id),
                        true,
                    );
                }
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        "show" | "view" | "cat" | "inspect" => {
            if tail.is_empty() {
                println!("  {} usage: /skill show <id>", ui.muted("skill:"));
                return;
            }
            match find_skill(worktree, tail) {
                Ok(s) => print_skill_detail_card(&s, &prefs.disabled_skills, ui),
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        "new" | "create" => {
            let mut np = tail.split_whitespace();
            let id = np.next().unwrap_or("");
            let scope = np.next().unwrap_or("repo");
            let (dir, src) = if scope.eq_ignore_ascii_case("user") {
                match user_skills_dir() {
                    Some(d) => (d, SkillSource::User),
                    None => {
                        println!("  {} could not determine user skills dir", ui.red("✕"));
                        return;
                    }
                }
            } else {
                (repo_skills_dir(worktree), SkillSource::Repo)
            };
            match scaffold_skill_template(&dir, id, "", src) {
                Ok(path) => ui.step_rust(
                    "SKILL CREATED",
                    &format!(
                        "created {} [{}] — edit it & use `/skill show {id}`",
                        path.display(),
                        src.tag()
                    ),
                    true,
                ),
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        "remove" | "rm" | "delete" | "uninstall" => {
            let mut rp = tail.split_whitespace();
            let id = rp.next().unwrap_or("");
            let force = matches!(rp.next(), Some("yes") | Some("y"));
            let skill = match find_skill(worktree, id) {
                Ok(s) => s,
                Err(e) => {
                    println!("  {} {}", ui.red("✕"), e);
                    return;
                }
            };
            if skill.source == SkillSource::BuiltIn {
                ui.step_rust(
                    "SKILL",
                    &format!(
                        "built-in '{}' cannot be deleted — use `/skill disable {}` instead",
                        skill.id, skill.id
                    ),
                    false,
                );
                return;
            }
            let ok = if force {
                true
            } else if io::stdin().is_terminal() {
                ask_owner_yes_no(&format!(
                    "Delete skill '{}' [{}] file? [y/N]: ",
                    skill.id,
                    skill.source.tag()
                ))
            } else {
                ui.step_rust(
                    "SKILL",
                    &format!(
                        "confirmation required — run `/skill remove {} yes`",
                        skill.id
                    ),
                    false,
                );
                return;
            };
            if ok {
                match remove_skill_file(&skill) {
                    Ok(path) => {
                        if active_skill.as_ref().is_some_and(|a| a.id == skill.id) {
                            *active_skill = None;
                            prefs.active_skill = None;
                            let _ = prefs.save(state_dir);
                        }
                        ui.step_rust(
                            "SKILL REMOVED",
                            &format!("deleted {}", path.display()),
                            true,
                        );
                    }
                    Err(e) => println!("  {} {}", ui.red("✕"), e),
                }
            }
        }
        "search" | "find" => {
            let online = tail
                .split_whitespace()
                .any(|t| t == "--online" || t == "-o");
            let query: String = tail
                .split_whitespace()
                .filter(|t| *t != "--online" && *t != "-o")
                .collect::<Vec<_>>()
                .join(" ");
            if online {
                if query.is_empty()
                    || (query.starts_with('<') && query.ends_with('>'))
                    || query.eq_ignore_ascii_case("query")
                {
                    println!(
                        "  {} replace the placeholder with a real keyword, e.g.  /skill search --online security   or   /skill search --online react",
                        ui.muted("tip:")
                    );
                    return;
                }
                ui.step_rust(
                    "SKILL SEARCH",
                    &format!("querying skills.sh registry for '{query}' (read-only HTTPS)…"),
                    true,
                );
                match search_online_skills(&query, 8) {
                    Ok(hits) if hits.is_empty() => {
                        ui.step_rust(
                            "SKILL SEARCH",
                            &format!("no online matches for '{query}'"),
                            false,
                        );
                    }
                    Ok(hits) => {
                        ui.online_skills_card(
                            &format!("ONLINE SKILLS.SH · '{query}'"),
                            &hits,
                            "Install: /skill install <owner/repo/skill>  (previews & asks confirmation; scripts never run)",
                        );
                    }
                    Err(e) => println!("  {} {}", ui.red("✕"), e),
                }
            } else {
                let hits = search_local_skills(worktree, &query, &prefs.disabled_skills);
                if hits.is_empty() {
                    ui.step_rust(
                        "SKILL SEARCH",
                        &format!(
                            "no local matches for '{query}' (try: /skill search --online {query})"
                        ),
                        false,
                    );
                    return;
                }
                let shown: Vec<LocalSkillSearchHit> = hits.into_iter().take(15).collect();
                ui.skill_list_card(
                    &format!(
                        "LOCAL SKILLS · {}",
                        if query.is_empty() { "all" } else { &query }
                    ),
                    &shown,
                    "Import: /skill import <id>  ·  Online: /skill search --online security  ·  Toggle: /skills",
                );
            }
        }
        "import" => {
            let mut ip = tail.split_whitespace();
            let pick = ip.next().unwrap_or("");
            let explicit_yes = matches!(ip.next(), Some("yes") | Some("y"));
            let cands = discover_external_local_skills();
            if cands.is_empty() {
                ui.step_rust(
                    "SKILL IMPORT",
                    "no external SKILL.md files found (~/.agents/skills, ~/.gemini/config/skills)",
                    false,
                );
                return;
            }
            if pick.is_empty() || pick.eq_ignore_ascii_case("list") {
                let mut rows: Vec<LocalSkillSearchHit> = cands
                    .iter()
                    .map(|c| LocalSkillSearchHit {
                        id: c.id.clone(),
                        description: if c.raw_valid {
                            c.description.clone()
                        } else {
                            format!(
                                "Cannot auto-import: {}",
                                c.warning.as_deref().unwrap_or("invalid or oversized")
                            )
                        },
                        source_label: c.origin.clone(),
                        installed: false,
                        enabled: false,
                        valid: c.raw_valid,
                        size_bytes: c.size_bytes,
                        score: 1,
                    })
                    .collect();
                rows.sort_by(|a, b| b.valid.cmp(&a.valid).then_with(|| a.id.cmp(&b.id)));
                rows.truncate(20);
                ui.skill_list_card(
                    "IMPORTABLE LOCAL SKILLS",
                    &rows,
                    "Import: /skill import <id>  (previews & asks confirmation; pure Markdown only, >12KB skipped)",
                );
                return;
            }
            let Some(cand) = cands.iter().find(|c| c.id.eq_ignore_ascii_case(pick)) else {
                ui.step_rust(
                    "SKILL IMPORT",
                    &format!("external skill '{pick}' not found (run `/skill import` to list)"),
                    false,
                );
                return;
            };
            if !cand.raw_valid {
                ui.step_rust(
                    "SKILL IMPORT",
                    &format!(
                        "cannot import '{}': {}",
                        cand.id,
                        cand.warning.as_deref().unwrap_or("invalid format")
                    ),
                    false,
                );
                return;
            }
            let Ok(raw_md) = std::fs::read_to_string(&cand.path) else {
                ui.step_rust("SKILL IMPORT", "failed to read source file", false);
                return;
            };
            let Some(dest_dir) = user_skills_dir() else {
                ui.step_rust("SKILL IMPORT", "cannot resolve ~/.config/qtr/skills", false);
                return;
            };
            confirm_and_install_skill(
                &dest_dir,
                SkillSource::User,
                &cand.path.display().to_string(),
                &raw_md,
                explicit_yes,
                ui,
            );
        }
        "install" | "add" => {
            let mut ip = tail.split_whitespace();
            let src_arg = ip.next().unwrap_or("");
            let mut scope = "user";
            let mut explicit_yes = false;
            for tok in ip {
                match tok.to_ascii_lowercase().as_str() {
                    "repo" | "local" => scope = "repo",
                    "user" | "global" => scope = "user",
                    "yes" | "y" | "confirm" => explicit_yes = true,
                    _ => {}
                }
            }
            if src_arg.is_empty() {
                println!(
                    "  {} usage: /skill install <local-path | https://url | owner/repo/skill> [user|repo]",
                    ui.muted("skill:")
                );
                return;
            }
            let (dest_dir, dest_src) = if scope == "repo" {
                (repo_skills_dir(worktree), SkillSource::Repo)
            } else {
                match user_skills_dir() {
                    Some(d) => (d, SkillSource::User),
                    None => {
                        println!("  {} cannot resolve user skills directory", ui.red("✕"));
                        return;
                    }
                }
            };
            let loaded = if src_arg.starts_with("https://") {
                fetch_https_markdown(src_arg).map(|md| (src_arg.to_string(), md))
            } else if Path::new(src_arg).exists() {
                let p = Path::new(src_arg);
                let md_path = if p.is_dir() {
                    p.join("SKILL.md")
                } else {
                    p.to_path_buf()
                };
                std::fs::read_to_string(&md_path)
                    .map(|md| (md_path.display().to_string(), md))
                    .map_err(|e| {
                        crate::error::RunnerError::new(
                            crate::error::StopKind::IoError,
                            format!("read {}: {e}", md_path.display()),
                        )
                    })
            } else if let Some((repo, skill_id)) = src_arg.rsplit_once('/') {
                let urls = resolve_github_skill_raw_urls(repo, skill_id);
                if urls.is_empty() {
                    Err(crate::error::RunnerError::new(
                        crate::error::StopKind::ConfigError,
                        "expected local path, https:// URL, or owner/repo/skill slug",
                    ))
                } else {
                    let mut fetched = None;
                    for u in urls {
                        if let Ok(md) = fetch_https_markdown(&u) {
                            fetched = Some((u, md));
                            break;
                        }
                    }
                    fetched.ok_or_else(|| {
                        crate::error::RunnerError::new(
                            crate::error::StopKind::IoError,
                            format!("could not locate SKILL.md for '{src_arg}' on raw.githubusercontent.com"),
                        )
                    })
                }
            } else {
                Err(crate::error::RunnerError::new(
                    crate::error::StopKind::ConfigError,
                    format!(
                        "source '{src_arg}' not found (use path, https:// URL, or owner/repo/skill)"
                    ),
                ))
            };
            match loaded {
                Ok((origin, raw_md)) => {
                    confirm_and_install_skill(
                        &dest_dir,
                        dest_src,
                        &origin,
                        &raw_md,
                        explicit_yes,
                        ui,
                    );
                }
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
        _ => {
            // Pin skill (and optionally run a goal right away with it).
            match find_skill(worktree, sub) {
                Ok(s) => {
                    // Ensure explicitly pinned skill is enabled.
                    prefs
                        .disabled_skills
                        .retain(|d| !d.eq_ignore_ascii_case(&s.id));
                    *active_skill = Some(s.clone());
                    prefs.active_skill = Some(s.id.clone());
                    let _ = prefs.save(state_dir);
                    ui.step_rust(
                        "SKILL",
                        &format!(
                            "pinned '{}' [{}] (mode={})",
                            s.id,
                            s.source.tag(),
                            skill_mode.as_str()
                        ),
                        true,
                    );
                    if !tail.is_empty() {
                        if !live {
                            println!(
                                "  {} {}",
                                ui.amber("DRY RUN"),
                                ui.muted("Skill pinned. Type /exec on to run it live.")
                            );
                        } else if let Some(lead) = build_session_lead(
                            engine_mode,
                            lead_provider,
                            codex_cfg,
                            agy_lead_cfg,
                            claude_cfg,
                            gemini_cfg,
                        ) {
                            let _ = base_args;
                            let pool = list_enabled_skills(worktree, &prefs.disabled_skills);
                            let briefs = build_skill_briefs(&s, tail);
                            repo_memory.record_and_save(
                                state_dir,
                                "Owner",
                                MemoryKind::Chat,
                                &format!("/skill {} {tail}", s.id),
                            );
                            run_discussion_flow(
                                worktree,
                                state_dir,
                                &lead,
                                agy_cfg,
                                tail,
                                &briefs,
                                default_rounds,
                                subagent_timeout_secs,
                                max_parallel_subagents,
                                approval_policy,
                                session_access,
                                &pool,
                                Some(&s),
                                *skill_mode,
                                verify_snapshot,
                                repo_memory,
                                ui,
                            );
                        } else {
                            println!(
                                "  {} no-codex mode has no Lead engine; use /engine agy-solo or /engine dual.",
                                ui.amber("!")
                            );
                        }
                    }
                }
                Err(e) => println!("  {} {}", ui.red("✕"), e),
            }
        }
    }
}

fn confirm_and_install_skill(
    dest_dir: &Path,
    dest_src: SkillSource,
    origin: &str,
    raw_md: &str,
    explicit_yes: bool,
    ui: Ui,
) {
    let preview = match parse_skill_markdown(raw_md, dest_src) {
        Ok(p) => p,
        Err(reason) => {
            ui.step_rust("SKILL REJECTED", &reason, false);
            return;
        }
    };
    let mut lines = vec![
        format!("Skill ID:    {}  ->  {} [{}]", preview.id, dest_dir.display(), dest_src.tag()),
        format!("Origin:      {origin}"),
        format!("Size:        {} bytes (~{} tokens)", raw_md.len(), preview.approx_tokens()),
        format!("Description: {}", preview.description),
        "Safety:      Pure Markdown guidance ONLY (scripts ignored, --sandbox stays ON). Review for prompt-injection before confirming.".to_string(),
        "---".to_string(),
    ];
    for l in preview.body.lines().take(12) {
        lines.push(l.to_string());
    }
    if preview.body.lines().count() > 12 {
        lines.push("… (more lines truncated in preview)".to_string());
    }
    ui.notice_card("CONFIRM /skill INSTALL — PREVIEW", &lines, Tone::Warn);

    let confirmed = if explicit_yes {
        true
    } else if io::stdin().is_terminal() {
        ask_owner_yes_no(&format!(
            "Install skill '{}' into [{}]? [y/N]: ",
            preview.id,
            dest_src.tag()
        ))
    } else {
        ui.step_rust(
            "SKILL",
            "confirmation required — pass `yes` (or confirm interactively in terminal)",
            false,
        );
        return;
    };

    if !confirmed {
        ui.step_rust("SKILL", "installation cancelled", true);
        return;
    }

    match install_skill_markdown(dest_dir, dest_src, raw_md) {
        Ok((saved, path)) => ui.step_rust(
            "SKILL INSTALLED",
            &format!(
                "{} -> {} (use `/skill show {}` or `/skills`)",
                saved.id,
                path.display(),
                saved.id
            ),
            true,
        ),
        Err(e) => println!("  {} {}", ui.red("✕"), e),
    }
}

#[cfg(test)]
mod pref_tests {
    use super::*;

    #[test]
    fn lead_model_prefs_never_leak_between_providers() {
        assert!(is_openai_model_id("gpt-5.4"));
        assert!(is_openai_model_id("o4-mini"));
        assert!(!is_openai_model_id("gemini-helium"));

        // Legacy shared slot holding a Gemini model must not reach Codex...
        let legacy = EnginePreferences {
            lead_model: Some("gemini-helium".to_string()),
            ..EnginePreferences::default()
        };
        assert_eq!(saved_lead_model_for(&legacy, EngineMode::Dual), None);
        // ...but is still valid for AGY-Solo.
        assert_eq!(
            saved_lead_model_for(&legacy, EngineMode::AgySolo).as_deref(),
            Some("gemini-helium")
        );

        // Per-provider entries win and stay independent.
        let mut both = EnginePreferences::default();
        both.lead_models
            .insert("codex".to_string(), "gpt-5.4".to_string());
        both.lead_models
            .insert("agy".to_string(), "gemini-neon".to_string());
        assert_eq!(
            saved_lead_model_for(&both, EngineMode::Dual).as_deref(),
            Some("gpt-5.4")
        );
        assert_eq!(
            saved_lead_model_for(&both, EngineMode::AgySolo).as_deref(),
            Some("gemini-neon")
        );
    }

    #[test]
    fn preferences_with_per_provider_models_round_trip_through_toml() {
        let dir = std::env::temp_dir().join(format!("qtr-prefs-rt-{}", std::process::id()));
        let mut prefs = EnginePreferences {
            lead_model: Some("gpt-5.4".to_string()),
            ..EnginePreferences::default()
        };
        prefs
            .lead_models
            .insert("codex".to_string(), "gpt-5.4".to_string());
        prefs.save(&dir).unwrap();
        let loaded = EnginePreferences::load(&dir).expect("prefs reload");
        assert_eq!(
            loaded.lead_models.get("codex").map(String::as_str),
            Some("gpt-5.4")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
