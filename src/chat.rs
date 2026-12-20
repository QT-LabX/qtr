use std::fs;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{AgyConfig, AgyLeadConfig, Budgets, CodexConfig, Config, SessionAccess};
use crate::engine::{LeadBackend, LeadEngine, LeadRequest};
use crate::error::{RunnerError, StopKind};
use crate::images::{AttachedImage, format_image_prompt_section};
use crate::memory::{DEFAULT_PROMPT_MEMORY_CHARS, RepoMemory};
use crate::process::{extract_denied_actions, run_command_bounded};
use crate::sanitize::sanitize_and_truncate;
use crate::schemas::{
    CodexChatTurn, CodexDebateStep, CodexPermissionDecision, SubagentBrief, SubagentFollowUp,
    parse_codex_chat_turn, parse_codex_debate_step, parse_codex_permission_decision,
    write_schema_files,
};
use crate::skills::{
    SkillPack, SkillRoutingMode, format_skill_catalog_for_lead, format_subagent_skill_section,
};
use crate::state::make_run_id;
use crate::ui::{SubagentVisualState, Tone, Ui};

pub const MAX_DEBATE_ROUNDS: u32 = 12;
pub const MAX_SUBAGENTS: usize = 6;
pub const DEFAULT_SUBAGENT_TIMEOUT_SECS: u64 = 600;
pub const DEFAULT_MAX_PARALLEL_SUBAGENTS: usize = 3;
const AGY_REPLY_MAX_BYTES: usize = 6500;
const CODEX_SYNTH_NOTE_MAX_BYTES: usize = 6000;
const SUBAGENT_TASK_MAX_BYTES: usize = 6000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalPolicy {
    Ask,
    Codex,
    Deny,
}

#[derive(Debug, Clone)]
pub struct SubagentOutcome {
    pub index: usize,
    pub name: String,
    pub role: String,
    pub assigned_skill: Option<String>,
    pub ok: bool,
    pub elapsed_secs: f64,
    pub reply: String,
    pub denied_actions: Vec<String>,
    pub total_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    pub conversation_id: Option<String>,
}

#[derive(Clone)]
struct SubagentTask {
    index: usize,
    name: String,
    role: String,
    assigned_skill: Option<String>,
    prompt: String,
    conversation_id: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedAgyEnvelope {
    ok: bool,
    reply: String,
    denied_actions: Vec<String>,
    total_tokens: Option<u64>,
    thinking_tokens: Option<u64>,
    conversation_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotStatus {
    Queued,
    Running,
    Done,
}

#[derive(Debug, Clone)]
struct LiveSlot {
    status: SlotStatus,
    ok: bool,
    timed_out: bool,
    retried: bool,
    started_at: Option<Instant>,
    elapsed_secs: f64,
    reply: String,
    denied_actions: Vec<String>,
    total_tokens: Option<u64>,
    thinking_tokens: Option<u64>,
    conversation_id: Option<String>,
}

/// Runs one read-only multi-turn conversational turn through the active `LeadEngine`
/// (`Codex` in `dual` mode, or isolated `--mode plan --sandbox` `AGY-LEAD` in `agy-solo` mode).
#[allow(clippy::too_many_arguments)]
pub fn run_lead_chat_turn(
    worktree: &Path,
    branch: &str,
    state_dir: &Path,
    lead: &LeadEngine,
    memory: &RepoMemory,
    user_message: &str,
    enabled_skills: &[SkillPack],
    pinned_skill: Option<&SkillPack>,
    skill_mode: SkillRoutingMode,
    verify_snapshot: Option<&str>,
    services_section: &str,
    access: SessionAccess,
    images: &[AttachedImage],
    ui: Ui,
) -> Result<(CodexChatTurn, Option<crate::limits::QuotaInfo>), RunnerError> {
    fs::create_dir_all(state_dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("create state dir {}: {e}", state_dir.display()),
        )
    })?;
    let schemas = write_schema_files(&state_dir.join("schemas"))?;
    let run_id = make_run_id();
    let last_msg_path = state_dir.join(format!("lead-chat-{run_id}.last.json"));
    let lead_name = lead.backend.display_name();

    let catalog = format_skill_catalog_for_lead(enabled_skills, pinned_skill, skill_mode);
    let (custom_agents, _agent_warn) = crate::agents::load_agent_profiles(worktree);
    let custom_agents_section = crate::agents::format_agent_profiles_for_lead(&custom_agents);
    let catalog_with_agents = format!("{catalog}{custom_agents_section}");
    let prompt = format!(
        "{}{}",
        build_chat_prompt(
            lead_name,
            worktree,
            branch,
            memory,
            user_message,
            &catalog_with_agents,
            verify_snapshot,
            services_section,
            access,
        ),
        format_image_prompt_section(images)
    );
    let image_paths: Vec<std::path::PathBuf> =
        images.iter().map(|i| i.staged_path.clone()).collect();
    let resp = invoke_lead_with_no_tools_retry(
        lead,
        &format!("{lead_name} chat"),
        &prompt,
        &schemas.codex_chat,
        worktree,
        Some(&last_msg_path),
        &image_paths,
        Duration::from_secs(120),
        "thinking…",
        ui,
    )?;

    let turn = parse_codex_chat_turn(&resp.json_payload)?;
    Ok((turn, resp.quota_snapshot))
}

#[allow(clippy::too_many_arguments)]
fn invoke_lead_with_no_tools_retry(
    lead: &LeadEngine,
    role_label: &str,
    prompt: &str,
    schema_path: &Path,
    worktree: &Path,
    last_msg_path: Option<&Path>,
    images: &[std::path::PathBuf],
    timeout: Duration,
    initial_activity: &str,
    ui: Ui,
) -> Result<crate::engine::LeadResponse, RunnerError> {
    match lead.invoke(
        LeadRequest {
            role_label,
            prompt,
            schema_path,
            worktree,
            last_msg_path,
            lead_conversation_id: None,
            model_override: None,
            images,
            timeout,
            initial_activity,
        },
        ui,
    ) {
        Ok(resp) => Ok(resp),
        Err(e) if e.kind == StopKind::PermissionDenied => {
            ui.step_rust(
                "RETRY",
                &format!(
                    "{} attempted a denied tool; retrying JSON-only (sandbox stays ON)",
                    lead.backend.display_name()
                ),
                true,
            );
            let retry_prompt = format!(
                "CRITICAL RETRY: Your previous attempt invoked a denied tool (e.g. Bash/shell) and produced no JSON.\n\
You are strictly a read-only coordinator router with NO Bash/shell/command access.\n\
Do NOT invoke ANY tool or shell command. Return ONLY the strict JSON object directly from the prompt context below.\n\n{prompt}"
            );
            lead.invoke(
                LeadRequest {
                    role_label,
                    prompt: &retry_prompt,
                    schema_path,
                    worktree,
                    last_msg_path,
                    lead_conversation_id: None,
                    model_override: None,
                    images,
                    timeout,
                    initial_activity: "retrying without tools…",
                },
                ui,
            )
        }
        Err(e) => Err(e),
    }
}

fn subagent_access_rules(access: SessionAccess) -> &'static str {
    match access {
        SessionAccess::ReadOnly => {
            "- STRICT READ-ONLY MODE: Do NOT run Bash/shell commands or edit/create any files.\n\
- Do NOT call tools that require permission approvals."
        }
        SessionAccess::Edit => {
            "- OWNER-CONFIRMED EDIT MODE (--sandbox ON): You MAY create or edit files inside this repository workspace when the task asks for it (e.g. writing markdown reports or patching code).\n\
- Do NOT run destructive shell commands, git commit, git push, modify global settings, or touch secrets."
        }
        SessionAccess::Auto => {
            "- OWNER-CONFIRMED AUTO SANDBOX MODE (--sandbox ON): You MAY create/edit repository files AND run scoped local build/test commands inside this workspace when requested.\n\
- Preserve --sandbox at all times. NEVER run git commit, git push, rm -rf, deploy, modify global settings, or touch secrets."
        }
        SessionAccess::Full => {
            "- LEAD-DELEGATED FULL SANDBOX MODE (session-only, --sandbox ON): You MAY create/edit repository files, inspect the workspace, and run scoped local build/test commands inside this workspace (when the task asks for changes). If the owner only asked for an audit or plan, do NOT create unrequested report files — return findings directly. For Git state (branch, status, log, remotes, diff, worktrees), cite the Coordinator-Verified Git Snapshot directly instead of fighting `.git` sandbox errors. If you have a technical question or need clarification, ask Lead clearly — Lead is authorized to answer & confirm bounded work across follow-up rounds.\n\
- Preserve --sandbox at all times. NEVER run git commit, git push, git reset --hard, rm -rf, production DB drops/deploys, modify global settings, or touch secrets."
        }
    }
}

/// Resolves strictly 0 or 1 enabled skill for a sub-agent brief (never leaks disabled skills).
fn resolve_brief_skill<'a>(
    brief: &SubagentBrief,
    enabled_skills: &'a [SkillPack],
    pinned_skill: Option<&'a SkillPack>,
    skill_mode: SkillRoutingMode,
) -> Option<&'a SkillPack> {
    match skill_mode {
        SkillRoutingMode::Manual => pinned_skill,
        SkillRoutingMode::Auto => {
            if let Some(ref raw_id) = brief.skill {
                let id = raw_id.trim();
                if !id.is_empty()
                    && let Some(found) = enabled_skills
                        .iter()
                        .find(|s| s.id.eq_ignore_ascii_case(id))
                {
                    return Some(found);
                }
            }
            // If owner explicitly pinned a skill in auto mode and Lead didn't specify one, apply it.
            pinned_skill
        }
    }
}

/// Partitions sub-agent briefs into sequential topological waves based on `depends_on` slugs.
/// Items within the same wave run in parallel; unknown deps are ignored; cycles fall back safely.
pub(crate) fn partition_into_waves(briefs: &[SubagentBrief]) -> Vec<Vec<usize>> {
    use std::collections::HashSet;
    let n = briefs.len();
    if n == 0 {
        return Vec::new();
    }
    let known: HashSet<String> = briefs.iter().map(|b| b.name.to_ascii_lowercase()).collect();
    let mut done = vec![false; n];
    let mut done_names: HashSet<String> = HashSet::new();
    let mut waves = Vec::new();

    loop {
        let mut wave = Vec::new();
        for (i, b) in briefs.iter().enumerate() {
            if done[i] {
                continue;
            }
            let ready = b.depends_on.iter().all(|dep| {
                let d = dep.trim().to_ascii_lowercase();
                d.is_empty() || !known.contains(&d) || done_names.contains(&d)
            });
            if ready {
                wave.push(i);
            }
        }
        if wave.is_empty() {
            // Cycle fallback: flush all remaining items into one wave so nothing is ever dropped.
            let remaining: Vec<usize> = (0..n).filter(|&i| !done[i]).collect();
            if !remaining.is_empty() {
                waves.push(remaining);
            }
            break;
        }
        for &i in &wave {
            done[i] = true;
            done_names.insert(briefs[i].name.to_ascii_lowercase());
        }
        waves.push(wave);
        if done.iter().all(|&d| d) {
            break;
        }
    }
    waves
}

/// Spawns bounded AGY sub-agents (`--sandbox` ALWAYS enforced) using progressive per-sub-agent skill injection.
#[allow(clippy::too_many_arguments)]
pub fn run_parallel_agy_discussion(
    worktree: &Path,
    agy_cfg: &AgyConfig,
    briefs: &[SubagentBrief],
    enabled_skills: &[SkillPack],
    pinned_skill: Option<&SkillPack>,
    skill_mode: SkillRoutingMode,
    verify_snapshot: Option<&str>,
    access: SessionAccess,
    timeout_secs: u64,
    max_parallel: usize,
    ui: Ui,
) -> Vec<SubagentOutcome> {
    let verify_note = verify_snapshot
        .map(|v| format!("\n\n{v}"))
        .unwrap_or_default();
    let rules = subagent_access_rules(access);
    let role_prefix = match access {
        SessionAccess::ReadOnly => "read-only sub-agent",
        SessionAccess::Edit => "sandboxed edit-enabled sub-agent",
        SessionAccess::Auto => "sandboxed auto-enabled sub-agent",
        SessionAccess::Full => "Lead-delegated sandboxed sub-agent",
    };
    let capped_briefs: Vec<&SubagentBrief> = briefs.iter().take(MAX_SUBAGENTS).collect();
    let all_tasks: Vec<SubagentTask> = capped_briefs
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let assigned = resolve_brief_skill(b, enabled_skills, pinned_skill, skill_mode);
            let skill_note = assigned
                .map(|sk| format_subagent_skill_section(sk, b.skill_note.as_deref()))
                .unwrap_or_default();
            let prompt = format!(
                "You are a {role_prefix} in a multi-round technical collaboration coordinated by QT LabX Relay (qtr).\n\
Your name: {}\n\
Your role: {}\n\
IMPORTANT RULES:\n\
{rules}\n\
- Never use Sinhala Unicode script (U+0D80-U+0DFF); use plain English or Singlish (Latin letters).\n\
- Separate known facts/context from unverified assumptions.\n\
- Keep your reply focused strictly on your assigned lane, concise (<= 250 words), with crisp bullet points.{skill_note}{verify_note}\n\n\
Task:\n{}",
                sanitize_and_truncate(&b.name, 48),
                sanitize_and_truncate(&b.role, 80),
                sanitize_and_truncate(&b.task, SUBAGENT_TASK_MAX_BYTES)
            );
            SubagentTask {
                index: i + 1,
                name: b.name.clone(),
                role: b.role.clone(),
                assigned_skill: assigned.map(|s| s.id.clone()),
                prompt,
                conversation_id: None,
            }
        })
        .collect();

    let waves = partition_into_waves(&briefs[..capped_briefs.len()]);
    if waves.len() <= 1 {
        return run_parallel_agy_tasks(
            worktree,
            agy_cfg,
            all_tasks,
            access,
            timeout_secs,
            max_parallel,
            ui,
        );
    }
    let mut outcomes = Vec::with_capacity(all_tasks.len());
    for wave in waves {
        let wave_tasks: Vec<SubagentTask> = wave
            .into_iter()
            .filter_map(|idx| all_tasks.get(idx).cloned())
            .collect();
        let mut wave_out = run_parallel_agy_tasks(
            worktree,
            agy_cfg,
            wave_tasks,
            access,
            timeout_secs,
            max_parallel,
            ui,
        );
        outcomes.append(&mut wave_out);
    }
    outcomes.sort_by_key(|o| o.index);
    outcomes
}

/// Resumes specific AGY sub-agents in parallel for follow-up debate rounds via `--conversation <id>`.
/// Does NOT resend the assigned skill body on resume (already inside sub-agent context — saves tokens!).
#[allow(clippy::too_many_arguments)]
pub fn run_parallel_agy_followups(
    worktree: &Path,
    agy_cfg: &AgyConfig,
    previous: &[SubagentOutcome],
    follow_ups: &[SubagentFollowUp],
    round_num: u32,
    max_rounds: u32,
    access: SessionAccess,
    timeout_secs: u64,
    max_parallel: usize,
    ui: Ui,
) -> Vec<SubagentOutcome> {
    let rules = subagent_access_rules(access);
    let mut tasks = Vec::new();
    for fu in follow_ups.iter().take(MAX_SUBAGENTS) {
        let Some(prev) = previous.iter().find(|o| o.index == fu.index) else {
            continue;
        };
        let prompt = if prev.conversation_id.is_some() {
            format!(
                "Debate round {round_num}/{max_rounds} follow-up from the read-only technical lead.\n\
{rules}\n\
Never use Sinhala Unicode script (U+0D80-U+0DFF); use plain English or Singlish (Latin letters).\n\
Challenge assumptions, fill gaps, and reply concisely (<= 200 words) in plain text.\n\n\
Lead asks:\n{}",
                sanitize_and_truncate(&fu.message, SUBAGENT_TASK_MAX_BYTES)
            )
        } else {
            format!(
                "You are sub-agent '{}' ({}) in debate round {round_num}/{max_rounds}.\n\
{rules}\n\
Your previous summary:\n{}\n\n\
Lead follow-up:\n{}",
                sanitize_and_truncate(&prev.name, 48),
                sanitize_and_truncate(&prev.role, 80),
                sanitize_and_truncate(&prev.reply, 3200),
                sanitize_and_truncate(&fu.message, SUBAGENT_TASK_MAX_BYTES)
            )
        };
        tasks.push(SubagentTask {
            index: prev.index,
            name: prev.name.clone(),
            role: prev.role.clone(),
            assigned_skill: prev.assigned_skill.clone(),
            prompt,
            conversation_id: prev.conversation_id.clone(),
        });
    }

    run_parallel_agy_tasks(
        worktree,
        agy_cfg,
        tasks,
        access,
        timeout_secs,
        max_parallel,
        ui,
    )
}

fn should_auto_retry_subagent(env: &ParsedAgyEnvelope) -> bool {
    if env.ok || !env.denied_actions.is_empty() {
        return false;
    }
    let low = env.reply.to_ascii_lowercase();
    // Do not blindly retry invalid CLI flags/model errors or explicit auth failures.
    !(low.contains("invalid model")
        || low.contains("unknown flag")
        || low.contains("unauthorized")
        || low.contains("not logged in")
        || low.contains("permission denied"))
}

fn run_parallel_agy_tasks(
    worktree: &Path,
    agy_cfg: &AgyConfig,
    tasks: Vec<SubagentTask>,
    access: SessionAccess,
    timeout_secs: u64,
    max_parallel: usize,
    ui: Ui,
) -> Vec<SubagentOutcome> {
    let count = tasks.len();
    if count == 0 {
        return Vec::new();
    }
    let workers = max_parallel.clamp(1, count);

    let slots: Arc<Vec<Mutex<LiveSlot>>> = Arc::new(
        (0..count)
            .map(|_| {
                Mutex::new(LiveSlot {
                    status: SlotStatus::Queued,
                    ok: false,
                    timed_out: false,
                    retried: false,
                    started_at: None,
                    elapsed_secs: 0.0,
                    reply: String::new(),
                    denied_actions: Vec::new(),
                    total_tokens: None,
                    thinking_tokens: None,
                    conversation_id: None,
                })
            })
            .collect(),
    );

    let tasks_arc = Arc::new(tasks);
    let next_idx = Arc::new(AtomicUsize::new(0));
    let wall_start = Instant::now();
    let mut handles = Vec::new();

    for _ in 0..workers {
        let slots_ref = Arc::clone(&slots);
        let tasks_ref = Arc::clone(&tasks_arc);
        let queue_ref = Arc::clone(&next_idx);
        let worktree = worktree.to_path_buf();
        let agy_cfg = agy_cfg.clone();

        let handle = thread::spawn(move || {
            loop {
                let slot_idx = queue_ref.fetch_add(1, Ordering::SeqCst);
                if slot_idx >= tasks_ref.len() {
                    break;
                }
                let task = &tasks_ref[slot_idx];
                if let Ok(mut g) = slots_ref[slot_idx].lock() {
                    g.status = SlotStatus::Running;
                    g.started_at = Some(Instant::now());
                }
                let (mut elapsed, mut env) = invoke_agy_subagent(
                    &worktree,
                    &agy_cfg,
                    &task.prompt,
                    access.agy_subagent_mode(),
                    task.conversation_id.as_deref(),
                    timeout_secs,
                );
                // One bounded automatic retry on transient failure/crash/timeout (never on permission denials).
                if should_auto_retry_subagent(&env) {
                    if let Ok(mut g) = slots_ref[slot_idx].lock() {
                        g.retried = true;
                    }
                    let resume_cid = env
                        .conversation_id
                        .clone()
                        .or_else(|| task.conversation_id.clone());
                    let retry_prompt = if resume_cid.is_some() {
                        "Your previous attempt stopped unexpectedly. Please continue and complete your assigned task concisely, keeping all prior rules.".to_string()
                    } else {
                        task.prompt.clone()
                    };
                    let (retry_elapsed, retry_env) = invoke_agy_subagent(
                        &worktree,
                        &agy_cfg,
                        &retry_prompt,
                        access.agy_subagent_mode(),
                        resume_cid.as_deref(),
                        timeout_secs,
                    );
                    elapsed += retry_elapsed;
                    if retry_env.ok || retry_env.denied_actions.is_empty() {
                        env = retry_env;
                    }
                }
                let timed_out =
                    !env.ok && env.reply.to_ascii_lowercase().contains("exceeded timeout");
                if let Ok(mut g) = slots_ref[slot_idx].lock() {
                    g.status = SlotStatus::Done;
                    g.ok = env.ok;
                    g.timed_out = timed_out;
                    g.elapsed_secs = elapsed;
                    g.reply = env.reply;
                    g.denied_actions = env.denied_actions;
                    g.total_tokens = env.total_tokens;
                    g.thinking_tokens = env.thinking_tokens;
                    g.conversation_id =
                        env.conversation_id.or_else(|| task.conversation_id.clone());
                }
            }
        });
        handles.push(handle);
    }

    let is_tty = std::io::stdout().is_terminal();
    let mut frame: usize = 0;
    let total_lines = count + 1; // 1 header bar + N agent rows

    if is_tty {
        println!(
            "{}",
            ui.subagent_pool_header(
                0,
                workers,
                count.saturating_sub(workers),
                0,
                count,
                workers,
                0.0
            )
        );
        for (i, t) in tasks_arc.iter().enumerate() {
            let state = if i < workers {
                SubagentVisualState::Running
            } else {
                SubagentVisualState::Queued
            };
            println!(
                "{}",
                ui.subagent_tree_row_with_skill(
                    i + 1 == count,
                    t.index,
                    &t.name,
                    &t.role,
                    t.assigned_skill.as_deref(),
                    state,
                    0,
                    0.0,
                    None
                )
            );
        }
        let _ = std::io::stdout().flush();

        loop {
            thread::sleep(Duration::from_millis(90));
            frame = frame.wrapping_add(1);

            let mut done_n = 0usize;
            let mut run_n = 0usize;
            let mut queue_n = 0usize;
            let mut fail_n = 0usize;
            let mut rows = Vec::with_capacity(count);

            for (i, t) in tasks_arc.iter().enumerate() {
                let (vis, el, tok, retried) = slots[i]
                    .lock()
                    .map(|g| {
                        let (v, e, tk) = match g.status {
                            SlotStatus::Queued => {
                                queue_n += 1;
                                (SubagentVisualState::Queued, 0.0, None)
                            }
                            SlotStatus::Running => {
                                run_n += 1;
                                let e = g
                                    .started_at
                                    .map(|s| s.elapsed().as_secs_f64())
                                    .unwrap_or(0.0);
                                (SubagentVisualState::Running, e, None)
                            }
                            SlotStatus::Done => {
                                done_n += 1;
                                if g.ok {
                                    (SubagentVisualState::DoneOk, g.elapsed_secs, g.total_tokens)
                                } else {
                                    fail_n += 1;
                                    let st = if g.timed_out {
                                        SubagentVisualState::Timeout
                                    } else {
                                        SubagentVisualState::Failed
                                    };
                                    (st, g.elapsed_secs, None)
                                }
                            }
                        };
                        (v, e, tk, g.retried)
                    })
                    .unwrap_or((SubagentVisualState::Failed, 0.0, None, false));
                let display_role = if retried {
                    format!("{} [retry]", t.role)
                } else {
                    t.role.clone()
                };
                rows.push(ui.subagent_tree_row_with_skill(
                    i + 1 == count,
                    t.index,
                    &t.name,
                    &display_role,
                    t.assigned_skill.as_deref(),
                    vis,
                    frame,
                    el,
                    tok,
                ));
            }

            print!("\x1b[{total_lines}A");
            print!(
                "\r\x1b[2K{}\n",
                ui.subagent_pool_header(
                    done_n,
                    run_n,
                    queue_n,
                    fail_n,
                    count,
                    workers,
                    wall_start.elapsed().as_secs_f64()
                )
            );
            for row in rows {
                print!("\r\x1b[2K{row}\n");
            }
            let _ = std::io::stdout().flush();
            if done_n == count {
                break;
            }
        }
    }

    for h in handles {
        let _ = h.join();
    }

    let mut outcomes = Vec::with_capacity(count);
    let mut timeout_count = 0usize;
    let mut fail_count = 0usize;
    for (i, t) in tasks_arc.iter().enumerate() {
        let (
            ok,
            timed_out,
            elapsed_secs,
            reply,
            denied_actions,
            total_tokens,
            thinking_tokens,
            conv_id,
        ) = slots[i]
            .lock()
            .map(|g| {
                (
                    g.ok,
                    g.timed_out,
                    g.elapsed_secs,
                    g.reply.clone(),
                    g.denied_actions.clone(),
                    g.total_tokens,
                    g.thinking_tokens,
                    g.conversation_id.clone(),
                )
            })
            .unwrap_or((
                false,
                false,
                0.0,
                "internal lock error".to_string(),
                Vec::new(),
                None,
                None,
                None,
            ));
        if timed_out {
            timeout_count += 1;
        } else if !ok {
            fail_count += 1;
        }
        if !is_tty {
            let st = if ok {
                SubagentVisualState::DoneOk
            } else if timed_out {
                SubagentVisualState::Timeout
            } else {
                SubagentVisualState::Failed
            };
            println!(
                "{}",
                ui.subagent_tree_row_with_skill(
                    i + 1 == count,
                    t.index,
                    &t.name,
                    &t.role,
                    t.assigned_skill.as_deref(),
                    st,
                    0,
                    elapsed_secs,
                    total_tokens
                )
            );
        }
        if ok || !timed_out {
            ui.subagent_reply_lines(i + 1 == count, t.index, &t.name, &reply);
        }
        outcomes.push(SubagentOutcome {
            index: t.index,
            name: t.name.clone(),
            role: t.role.clone(),
            assigned_skill: t.assigned_skill.clone(),
            ok,
            elapsed_secs,
            reply,
            denied_actions,
            total_tokens,
            thinking_tokens,
            conversation_id: conv_id,
        });
    }

    if timeout_count > 0 {
        ui.notice_card(
            "SUB-AGENT TIMEOUT",
            &[
                format!(
                    "{timeout_count}/{count} sub-agent(s) hit the {timeout_secs}s timeout limit ({workers} parallel per wave)."
                ),
                "Tip: raise timeout via `/timeout 360` or lower wave size via `/concurrency 2` (saved automatically)."
                    .to_string(),
                if fail_count > 0 {
                    format!("{fail_count} additional sub-agent(s) returned non-timeout errors.")
                } else {
                    "Completed sub-agents above are preserved and sent to Lead.".to_string()
                },
            ],
            Tone::Warn,
        );
    }

    outcomes
}

/// Asks the active read-only `LeadEngine` (`Codex` or `AGY-LEAD`) to critique the current round's
/// sub-agent outputs and either send targeted follow-ups (`follow_up`) or conclude (`conclude`).
#[allow(clippy::too_many_arguments)]
pub fn run_lead_debate_step(
    worktree: &Path,
    state_dir: &Path,
    lead: &LeadEngine,
    user_request: &str,
    outcomes: &[SubagentOutcome],
    round_num: u32,
    max_rounds: u32,
    access: SessionAccess,
    skill_section: Option<&str>,
    ui: Ui,
) -> Result<CodexDebateStep, RunnerError> {
    let mut notes = String::new();
    for o in outcomes {
        let denied_note = if o.denied_actions.is_empty() {
            String::new()
        } else {
            format!(" denied={}", o.denied_actions.join(","))
        };
        notes.push_str(&format!(
            "\n[SA-{}] {} ({}) status={} elapsed={:.1}s{denied_note}:\n{}\n",
            o.index,
            o.name,
            o.role,
            if o.ok { "ok" } else { "failed" },
            o.elapsed_secs,
            sanitize_and_truncate(&o.reply, CODEX_SYNTH_NOTE_MAX_BYTES)
        ));
    }

    let schemas = write_schema_files(&state_dir.join("schemas"))?;
    let run_id = make_run_id();
    let last_msg_path = state_dir.join(format!("lead-debate-{run_id}.last.json"));
    let lead_name = lead.backend.display_name();

    let must_conclude = round_num >= max_rounds;
    let valid_indices: Vec<String> = outcomes.iter().map(|o| o.index.to_string()).collect();
    let instruction = if must_conclude {
        "This is the FINAL round. You MUST return action=\"conclude\" with a complete, clear final plan/summary, separating verified facts from unverified assumptions, and follow_ups=[]. LANGUAGE RULE: Never use Sinhala Unicode script (U+0D80-U+0DFF). If replying in Sinhala, ALWAYS use Singlish in plain English/Latin letters (or clear English).".to_string()
    } else {
        format!(
            "Multi-round debate skill protocol:\n\
- If important gaps, contradictions, missing QA/theme/security checks, or deeper questions remain, return action=\"follow_up\" with 1 targeted follow-up message per relevant sub-agent using ONLY these valid indices: [{}]. Do NOT invent indices that do not exist. Do NOT summarize prematurely!\n\
- SEQUENCING RULE: If a writer/builder sub-agent created or edited a file in this round, send a targeted follow_up ONLY to the verifier/QA sub-agent in the next round to re-check the final saved file (do NOT edit and verify the exact same file simultaneously in parallel).\n\
- Only return action=\"conclude\" early if every critical question is already completely resolved and final artifacts are verified.\n\
- LANGUAGE RULE: Never use Sinhala Unicode script (U+0D80-U+0DFF). ALWAYS write Singlish in plain English/Latin letters (or English), never Sinhala script.",
            valid_indices.join(", ")
        )
    };
    let skill_note = skill_section.unwrap_or("");
    let delegated_note = if access.is_lead_delegated() {
        "\nLEAD-DELEGATED FULL MODE ACTIVE (session-only, --sandbox ON): If any sub-agent asks a technical/design question or needs confirmation to continue bounded repo edits/tests inside --sandbox, answer and confirm it directly in your follow_up so work progresses without interrupting the owner. Still NEVER authorize git push, destructive ops, deploys, or secrets."
    } else {
        ""
    };

    let prompt = format!(
        "You are {lead_name}, the read-only technical lead reviewing AGY sub-agent outputs (round {round_num}/{max_rounds}).\n\
IMPORTANT: You have NO Bash/shell/command access. Do NOT call Bash, terminal, command, or file-editing tools. Reply immediately with strict JSON.\n\
{instruction}{delegated_note}{skill_note}\n\n\
Owner's request:\n{}\n\n\
Sub-agent responses (round {round_num}):{notes}",
        sanitize_and_truncate(user_request, 800)
    );

    let activity = if must_conclude {
        format!("synthesizing final plan (round {round_num}/{max_rounds})…")
    } else {
        format!("reviewing round {round_num}/{max_rounds} & drafting follow-ups…")
    };

    let resp = invoke_lead_with_no_tools_retry(
        lead,
        &format!("{lead_name} debate review"),
        &prompt,
        &schemas.codex_debate_step,
        worktree,
        Some(&last_msg_path),
        &[],
        Duration::from_secs(DEFAULT_SUBAGENT_TIMEOUT_SECS),
        &activity,
        ui,
    )?;
    parse_codex_debate_step(&resp.json_payload)
}

/// Asks the active read-only `LeadEngine` how to handle an AGY sub-agent's `denied_actions`.
pub fn run_lead_permission_review(
    worktree: &Path,
    state_dir: &Path,
    lead: &LeadEngine,
    outcome: &SubagentOutcome,
    brief_task: &str,
    ui: Ui,
) -> Result<CodexPermissionDecision, RunnerError> {
    let schemas = write_schema_files(&state_dir.join("schemas"))?;
    let run_id = make_run_id();
    let last_msg_path = state_dir.join(format!("lead-perm-{run_id}.last.json"));
    let lead_name = lead.backend.display_name();

    let prompt = format!(
        "You are {lead_name}, the read-only technical lead reviewing an AGY permission denial.\n\
Sub-agent: [SA-{}] {} ({})\n\
Task: {}\n\
Denied actions: {}\n\
Rules:\n\
- Choose APPROVE_RETRY_NO_TOOLS if the task can be answered purely from reasoning/knowledge without Bash or shell tools (best default for discussions!). Include a clear revised_task telling AGY not to use Bash/tools.\n\
- Choose APPROVE_AUTO_SANDBOX ONLY if scoped read-only sandboxed execution (`--mode auto --sandbox`) is genuinely needed and safe (never destructive, never remote git, never secrets).\n\
- Choose DENY if the requested action is risky, out of scope, or unnecessary.\n\
Return strict JSON matching the schema.",
        outcome.index,
        outcome.name,
        outcome.role,
        sanitize_and_truncate(brief_task, 500),
        outcome.denied_actions.join(", ")
    );

    let resp = lead.invoke(
        LeadRequest {
            role_label: &format!("{lead_name} permission review"),
            prompt: &prompt,
            schema_path: &schemas.codex_permission,
            worktree,
            last_msg_path: Some(&last_msg_path),
            lead_conversation_id: None,
            model_override: None,
            images: &[],
            timeout: Duration::from_secs(90),
            initial_activity: "reviewing permission request…",
        },
        ui,
    )?;
    parse_codex_permission_decision(&resp.json_payload)
}

/// Retries one AGY sub-agent once with either `plan` (no-tool) or `auto` (`--sandbox` preserved!).
pub fn retry_single_agy_subagent(
    worktree: &Path,
    agy_cfg: &AgyConfig,
    prev: &SubagentOutcome,
    mode: &str,
    revised_task: &str,
    timeout_secs: u64,
    ui: Ui,
) -> SubagentOutcome {
    let safe_mode = if mode == "auto" { "auto" } else { "plan" };
    let no_tools_rule = if safe_mode == "plan" {
        "Do NOT call Bash or any shell/edit tool. Reply in plain text directly from reasoning."
    } else {
        "Keep actions strictly read-only, non-destructive, and inside this repo. No commits, pushes, or secrets."
    };
    let prompt = format!(
        "Retry for sub-agent '{}' ({}).\n{}\n\nTask:\n{}",
        sanitize_and_truncate(&prev.name, 48),
        sanitize_and_truncate(&prev.role, 80),
        no_tools_rule,
        sanitize_and_truncate(revised_task, SUBAGENT_TASK_MAX_BYTES)
    );

    println!(
        "{}",
        ui.subagent_tree_row(
            true,
            prev.index,
            &prev.name,
            &format!("retry:{safe_mode}"),
            &agy_cfg.model,
            false,
            false,
            0,
            0.0
        )
    );
    let (elapsed, env) = invoke_agy_subagent(
        worktree,
        agy_cfg,
        &prompt,
        safe_mode,
        prev.conversation_id.as_deref(),
        timeout_secs,
    );
    println!(
        "{}",
        ui.subagent_tree_row(
            true,
            prev.index,
            &prev.name,
            &format!("retry:{safe_mode}"),
            &agy_cfg.model,
            true,
            env.ok,
            0,
            elapsed
        )
    );
    ui.subagent_reply_lines(true, prev.index, &prev.name, &env.reply);

    SubagentOutcome {
        index: prev.index,
        name: prev.name.clone(),
        role: prev.role.clone(),
        assigned_skill: prev.assigned_skill.clone(),
        ok: env.ok,
        elapsed_secs: elapsed,
        reply: env.reply,
        denied_actions: env.denied_actions,
        total_tokens: env.total_tokens,
        thinking_tokens: env.thinking_tokens,
        conversation_id: env.conversation_id.or_else(|| prev.conversation_id.clone()),
    }
}

fn invoke_agy_subagent(
    worktree: &Path,
    agy_cfg: &AgyConfig,
    prompt: &str,
    mode: &str,
    conversation_id: Option<&str>,
    timeout_secs: u64,
) -> (f64, ParsedAgyEnvelope) {
    let mut args = vec![
        "--print".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--model".to_string(),
        agy_cfg.model.clone(),
        "--effort".to_string(),
        agy_cfg.effort.clone(),
        "--mode".to_string(),
        mode.to_string(),
        "--sandbox".to_string(),
        // Disable AGY's hard wall-clock print timeout; QTR's activity-based idle watchdog handles real hangs.
        "--print-timeout".to_string(),
        "0s".to_string(),
    ];
    if let Some(cid) = conversation_id
        && !cid.trim().is_empty()
    {
        args.push("--conversation".to_string());
        args.push(cid.trim().to_string());
    }
    if agy_cfg.disable_slash_commands {
        args.push("--disable-slash-commands".to_string());
    }
    if agy_cfg.no_server {
        args.push("--no-server".to_string());
    }
    if let Some(ref sf) = agy_cfg.settings_file {
        args.push("--settings".to_string());
        args.push(sf.display().to_string());
    }

    let t0 = Instant::now();
    let res = run_command_bounded(
        &agy_cfg.bin,
        &args,
        worktree,
        None,
        Duration::from_secs(timeout_secs.max(1)),
    );
    let elapsed = t0.elapsed().as_secs_f64();

    let env = match res {
        Ok(out) if out.exit_code == Some(0) => parse_agy_discussion_envelope(&out.stdout),
        Ok(out) => {
            let msg = if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            };
            ParsedAgyEnvelope {
                ok: false,
                reply: format!(
                    "exit {:?}: {}",
                    out.exit_code,
                    sanitize_and_truncate(msg.trim(), 300)
                ),
                denied_actions: Vec::new(),
                total_tokens: None,
                thinking_tokens: None,
                conversation_id: None,
            }
        }
        Err(e) => ParsedAgyEnvelope {
            ok: false,
            reply: sanitize_and_truncate(&e.message, 300),
            denied_actions: Vec::new(),
            total_tokens: None,
            thinking_tokens: None,
            conversation_id: None,
        },
    };
    (elapsed, env)
}

/// Parses the real `agy 1.6.1 --output-format json` envelope cleanly without dumping raw JSON.
fn parse_agy_discussion_envelope(stdout: &str) -> ParsedAgyEnvelope {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return ParsedAgyEnvelope {
            ok: false,
            reply: "(empty response)".to_string(),
            denied_actions: Vec::new(),
            total_tokens: None,
            thinking_tokens: None,
            conversation_id: None,
        };
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let denied = extract_denied_actions(&val);
        let usage = val.get("usage");
        let total_tokens = usage
            .and_then(|u| u.get("total_tokens"))
            .and_then(Value::as_u64);
        let thinking_tokens = usage
            .and_then(|u| u.get("thinking_tokens"))
            .and_then(Value::as_u64);
        let conversation_id = val
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let text = ["response", "result", "text", "message", "summary"]
            .iter()
            .find_map(|k| val.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| sanitize_and_truncate(s, AGY_REPLY_MAX_BYTES));

        if let Some(reply) = text {
            return ParsedAgyEnvelope {
                ok: true,
                reply,
                denied_actions: denied,
                total_tokens,
                thinking_tokens,
                conversation_id,
            };
        }

        if let Some(so) = val.get("structured_output") {
            let reply = so
                .get("summary")
                .and_then(Value::as_str)
                .map(|s| sanitize_and_truncate(s.trim(), AGY_REPLY_MAX_BYTES))
                .unwrap_or_else(|| sanitize_and_truncate(&so.to_string(), AGY_REPLY_MAX_BYTES));
            return ParsedAgyEnvelope {
                ok: true,
                reply,
                denied_actions: denied,
                total_tokens,
                thinking_tokens,
                conversation_id,
            };
        }

        if !denied.is_empty() {
            let tok_note = total_tokens
                .map(|t| format!(" · {t} tokens"))
                .unwrap_or_default();
            return ParsedAgyEnvelope {
                ok: false,
                reply: format!(
                    "permission denied for: {} (empty response{tok_note})",
                    denied.join(", ")
                ),
                denied_actions: denied,
                total_tokens,
                thinking_tokens,
                conversation_id,
            };
        }

        return ParsedAgyEnvelope {
            ok: false,
            reply: "AGY returned empty response".to_string(),
            denied_actions: Vec::new(),
            total_tokens,
            thinking_tokens,
            conversation_id,
        };
    }

    ParsedAgyEnvelope {
        ok: true,
        reply: sanitize_and_truncate(trimmed, AGY_REPLY_MAX_BYTES),
        denied_actions: Vec::new(),
        total_tokens: None,
        thinking_tokens: None,
        conversation_id: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_chat_prompt(
    lead_name: &str,
    worktree: &Path,
    branch: &str,
    memory: &RepoMemory,
    user_message: &str,
    skill_catalog: &str,
    verify_snapshot: Option<&str>,
    services_section: &str,
    access: SessionAccess,
) -> String {
    let mem_block = memory.render_prompt_context(user_message, DEFAULT_PROMPT_MEMORY_CHARS);
    let memory_section = if mem_block.is_empty() {
        "Persistent Repo Memory: (none yet — fresh session)\n".to_string()
    } else {
        format!(
            "Persistent Repo Memory (automatically restored across qtr restarts until owner runs `/reset`; use this to recall prior tasks, audits, and decisions):\n{mem_block}"
        )
    };
    let owner_msg = sanitize_and_truncate(user_message, 1200);
    let verify_note = verify_snapshot
        .map(|v| format!("\n\n{v}"))
        .unwrap_or_default();
    let subagent_cap_note = match access {
        SessionAccess::ReadOnly => {
            "Sub-agent Session Access: READ-ONLY (`--mode plan --sandbox`). Sub-agents CANNOT edit files or run shell commands. Tell the owner they can run `/access edit` or `/access auto` if they want sub-agents to create/edit files or run local tests."
        }
        SessionAccess::Edit => {
            "Sub-agent Session Access: EDIT (`--mode accept-edits --sandbox`, owner-confirmed). Sub-agents CAN create and edit files inside this repository workspace (e.g., reports or fixes) when assigned, while `--sandbox` stays ON and no git commit/push is allowed."
        }
        SessionAccess::Auto => {
            "Sub-agent Session Access: AUTO (`--mode auto --sandbox`, owner-confirmed). Sub-agents CAN create/edit files AND run scoped local test/build commands inside `--sandbox` when assigned (no git commit/push/destructive commands)."
        }
        SessionAccess::Full => {
            "Sub-agent Session Access: FULL / LEAD-DELEGATED (session-only, owner-confirmed once with warning, `--sandbox` ON). You (Lead) are authorized to directly approve starting/stopping repo-detected dev services (`start_service`/`stop_service`), answer sub-agent technical clarifications, and approve bounded sandboxed edits/builds/tests without prompting the owner. Use the Coordinator-Verified Git Snapshot below for exact Git status/branch/log/remotes/worktrees (works even on linked Git worktrees). During read-only audit/plan requests, instruct sub-agents NOT to create unrequested files unless the owner asked to save one. Hard limits remain enforced by Rust: `--sandbox` stays ON, only detected repo services, no `git push`/destructive ops/global edits/secrets."
        }
    };

    format!(
        "You are {lead_name}, the read-only technical lead inside QT LabX Relay (`qtr`).\n\
Repository: {} (branch: {branch})\n\
{subagent_cap_note}\n\
{services_section}
{skill_catalog}{verify_note}
CRITICAL TOOL RULE: You are a pure coordinator router with NO Bash/shell access. Do NOT invoke Bash, terminal, command, or file-editing tools (no `ls`, `find`, `grep`, `git`, or test commands). Reply immediately with strict JSON.
LANGUAGE RULE: Never use Sinhala Unicode script (U+0D80-U+0DFF). When replying in Sinhala, ALWAYS write Singlish using plain English/Latin letters (e.g. \"hari, api meka balamu\"), or English if the owner wrote English.
MEMORY RULE: If Persistent Repo Memory below contains prior turns, audits, or decisions from earlier sessions on this repository, use them directly when answering recall questions instead of claiming you have no history.
Choose exactly one `action` in strict JSON (always include `service_names`, use `[]` when not starting/stopping services):
- \"reply\": normal conversation or clarifying Q&A (rounds=null, subagents=[], service_names=[]).
- \"discuss_with_agy\": when the owner wants you to discuss, review, audit, debate, or (when Session Access is edit/auto/full) scaffold greenfield projects, create reports, or apply scoped fixes & QA loops with AGY sub-agents. Return 1 to {MAX_SUBAGENTS} focused `subagents` briefs (each with short slug `name`, `role`, `task`, optional `skill` ID from the enabled Skill Routing list above or `null`, and optional concise `skill_note` explaining HOW that agent should apply the skill or `null`). YOU decide `rounds` dynamically between 1 and {MAX_DEBATE_ROUNDS} based on task complexity (e.g., 1-2 for quick checks, 3-6 for audits/fixes, 6-12 for full greenfield build + test + QA + re-audit loops; stop early as soon as done), service_names=[]. SEQUENCING RULE: Round 1 sub-agents run in parallel! Never assign a verifier/QA agent to inspect a brand-new or edited deliverable in the same wave as the writer producing it — set `depends_on: [\"<writer-name>\"]` on the verifier brief (or dispatch verification in a follow-up round) so the writer finishes first.
- \"build_plan\": when the owner asks to start coding/building a formal multi-milestone roadmap after discussion (rounds=null, subagents=[], service_names=[]).
- \"start_service\": when the owner asks to run/start a local web app, frontend, backend, or dev server! Put exact detected service name(s) in `service_names` (e.g. `[\"frontend\"]` or `[\"backend\", \"frontend\"]` or `[\"dev\"]`). QTR will ask owner confirmation (or auto-approve in `full` mode), launch in a background process group without blocking chat, check startup health/URL, and capture logs! (rounds=null, subagents=[]).
- \"stop_service\": when the owner asks to stop/close running background dev server(s) (e.g. `service_names: [\"all\"]` or `[\"frontend\"]`). QTR cleanly terminates the process group(s). (rounds=null, subagents=[]).\n\n\
{memory_section}\nCurrent Owner message:\nOwner: {owner_msg}\n",
        worktree.display()
    )
}

#[allow(dead_code)]
fn _keep_types_referenced(
    _: LeadBackend,
    _: &CodexConfig,
    _: &AgyLeadConfig,
    _: &Budgets,
    _: &Config,
) {
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_agy_161_denied_actions_envelope() {
        let raw = r#"{"conversation_id":"a9de0add-cb6c-4e92-a04d-63528a02486b","status":"SUCCESS","response":"","duration_seconds":4.535888118,"num_turns":1,"usage":{"input_tokens":19326,"output_tokens":279,"thinking_tokens":177,"cache_read_tokens":0,"total_tokens":19605},"denied_actions":[{"action":"command","display_name":"Bash"}]}"#;
        let parsed = parse_agy_discussion_envelope(raw);
        assert!(!parsed.ok);
        assert_eq!(parsed.denied_actions, vec!["Bash"]);
        assert_eq!(parsed.total_tokens, Some(19605));
        assert_eq!(parsed.thinking_tokens, Some(177));
        assert_eq!(
            parsed.conversation_id.as_deref(),
            Some("a9de0add-cb6c-4e92-a04d-63528a02486b")
        );
        assert!(parsed.reply.contains("permission denied for: Bash"));
        assert!(!parsed.reply.contains("conversation_id"));
    }

    #[test]
    fn parses_real_agy_161_success_response_envelope() {
        let raw = r#"{"conversation_id":"abc","status":"SUCCESS","response":"Skills are SKILL.md modules.","duration_seconds":2.1,"num_turns":1,"usage":{"input_tokens":100,"output_tokens":20,"thinking_tokens":10,"total_tokens":120},"denied_actions":[]}"#;
        let parsed = parse_agy_discussion_envelope(raw);
        assert!(parsed.ok);
        assert_eq!(parsed.reply, "Skills are SKILL.md modules.");
        assert!(parsed.denied_actions.is_empty());
        assert_eq!(parsed.total_tokens, Some(120));
        assert_eq!(parsed.conversation_id.as_deref(), Some("abc"));
    }

    #[test]
    fn auto_retry_skips_success_denials_and_hard_errors() {
        let ok_env = ParsedAgyEnvelope {
            ok: true,
            reply: "done".to_string(),
            denied_actions: vec![],
            total_tokens: None,
            thinking_tokens: None,
            conversation_id: None,
        };
        assert!(!should_auto_retry_subagent(&ok_env));

        let denied_env = ParsedAgyEnvelope {
            ok: false,
            reply: "permission denied for: Bash".to_string(),
            denied_actions: vec!["Bash".to_string()],
            total_tokens: None,
            thinking_tokens: None,
            conversation_id: None,
        };
        assert!(!should_auto_retry_subagent(&denied_env));

        let invalid_model = ParsedAgyEnvelope {
            ok: false,
            reply: "exit Some(1): invalid model selection".to_string(),
            denied_actions: vec![],
            total_tokens: None,
            thinking_tokens: None,
            conversation_id: None,
        };
        assert!(!should_auto_retry_subagent(&invalid_model));

        let transient = ParsedAgyEnvelope {
            ok: false,
            reply: "exit Some(1): unexpected EOF from stream".to_string(),
            denied_actions: vec![],
            total_tokens: None,
            thinking_tokens: None,
            conversation_id: Some("cid-1".to_string()),
        };
        assert!(should_auto_retry_subagent(&transient));
    }

    #[test]
    fn partition_into_waves_orders_dependencies_and_handles_cycles() {
        let brief = |name: &str, deps: &[&str]| SubagentBrief {
            name: name.to_string(),
            role: "Role".to_string(),
            task: "Task".to_string(),
            skill: None,
            skill_note: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
        };
        let waves = partition_into_waves(&[
            brief("verifier", &["writer"]),
            brief("writer", &[]),
            brief("researcher", &[]),
        ]);
        assert_eq!(waves.len(), 2);
        assert_eq!(waves[0], vec![1, 2]);
        assert_eq!(waves[1], vec![0]);

        let cyc = partition_into_waves(&[brief("a", &["b"]), brief("b", &["a"])]);
        assert_eq!(cyc.len(), 1);
        assert_eq!(cyc[0], vec![0, 1]);
    }
}
