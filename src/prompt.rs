// The raw-TTY palette helpers are Unix-only; non-Unix builds use the plain line-input fallback.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

#[cfg(unix)]
use std::io::IsTerminal;
use std::io::{self, Write};
#[cfg(unix)]
use std::mem::MaybeUninit;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

use crate::error::{RunnerError, StopKind};
use crate::ui::Ui;
#[cfg(unix)]
use crate::ui::visible_len;

const MAX_VISIBLE_HINTS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintItem {
    pub insert: String,
    pub display: String,
    pub desc: String,
    pub append_space: bool,
}

#[derive(Debug, Clone, Default)]
pub struct HintContext {
    pub skill_ids: Vec<String>,
    pub lead_models: Vec<String>,
    pub dev_models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineInput {
    Line(String),
    Eof,
    Interrupted,
}

struct CommandSpec {
    cmd: &'static str,
    display: &'static str,
    desc: &'static str,
    takes_arg: bool,
}

const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        cmd: "/model",
        display: "/model [lead] [dev]",
        desc: "Interactive model picker & custom IDs",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/config",
        display: "/config [reset]",
        desc: "Full interactive settings & preferences",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/engine",
        display: "/engine [mode|a+b]",
        desc: "Scan installed AI CLIs & pick Lead/Dev pair",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/access",
        display: "/access [read-only|edit|auto|full]",
        desc: "Switch read-only/edit/auto/full mode (confirms)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/readonly",
        display: "/readonly [on|off]",
        desc: "Quickly lock/unlock read-only mode (confirms)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/lead-model",
        display: "/lead-model [m] [e]",
        desc: "Pick or set Lead model & effort",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/dev-model",
        display: "/dev-model [m] [e]",
        desc: "Pick or set AGY Dev model & effort",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/lead-effort",
        display: "/lead-effort [lvl]",
        desc: "Lead effort: none|low|medium|high|xhigh|max",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/dev-effort",
        display: "/dev-effort [lvl]",
        desc: "Dev effort: none|low|medium|high|xhigh|max",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/verify",
        display: "/verify [run|clear]",
        desc: "Run repo tests safely & share results with AI",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/dev",
        display: "/dev [start|stop|logs|popout]",
        desc: "Manage background dev servers (start/logs/stop)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/skill",
        display: "/skill [cmd|name]",
        desc: "Search, import, install, inspect, enable/disable skills",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/skills",
        display: "/skills",
        desc: "Interactive ON/OFF skill checklist & routing mode",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/discuss",
        display: "/discuss [N] [topic]",
        desc: "AI-led multi-round loop (1-12) with AGY sub-agents",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/rounds",
        display: "/rounds <1-12>",
        desc: "Set default max AI loop rounds (AI decides up to 12)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/timeout",
        display: "/timeout <secs>",
        desc: "Sub-agent timeout (30-900s, default 240)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/concurrency",
        display: "/concurrency <1-6>",
        desc: "Max parallel sub-agents per wave (default 3)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/plan",
        display: "/plan [goal]",
        desc: "Interactive Lead Q&A -> approve roadmap",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/run",
        display: "/run [N]",
        desc: "Execute approved roadmap milestones",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/doctor",
        display: "/doctor [live]",
        desc: "Check CLIs, git, locks, toolchains & stack",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/limit",
        display: "/limit [live]",
        desc: "Show Lead & Dev budget/quota cards",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/diff",
        display: "/diff [ref]",
        desc: "Show commits & diff stat since ref",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/git",
        display: "/git",
        desc: "Show live read-only Git snapshot (works on worktrees)",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/image",
        display: "/image [path|list|clear]",
        desc: "Attach screenshot/image for Lead (native Codex --image)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/undo",
        display: "/undo [ref] [exec]",
        desc: "Safe rollback (backup branch, dry-run first)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/report",
        display: "/report [path]",
        desc: "Export QTR-REPORT.md from ledger & git",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/update",
        display: "/update",
        desc: "Check latest GitHub Release & update options",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/status",
        display: "/status",
        desc: "Show latest checkpoint card & roadmap",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/roadmap",
        display: "/roadmap",
        desc: "Display current approved roadmap",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/init",
        display: "/init",
        desc: "Create starter roadmap.toml with stack detect",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/exec",
        display: "/exec on|off",
        desc: "Toggle live execution (default ON)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/dry",
        display: "/dry",
        desc: "Switch to safe offline dry-run mode",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/commit",
        display: "/commit on|off",
        desc: "Toggle local-only commit on ACCEPT",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/approvals",
        display: "/approvals ask|codex|deny",
        desc: "Control Lead approval of denied actions",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/qa-gate",
        display: "/qa-gate on|off",
        desc: "Toggle isolated AGY QA gate on /run",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/parallel",
        display: "/parallel on|off",
        desc: "Toggle parallel read-only checks on /run",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/fail-fast",
        display: "/fail-fast on|off",
        desc: "Toggle fail-fast sibling check cancel",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/show-quota",
        display: "/show-quota on|off",
        desc: "Toggle live `agy usage` check on /run",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/export",
        display: "/export [file.md]",
        desc: "Export session memory to secret-redacted Markdown",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/stats",
        display: "/stats",
        desc: "Show local memory, audit, and provider call stats",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/memory",
        display: "/memory [search|clear]",
        desc: "Inspect or BM25-search persistent repo memory",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/reset",
        display: "/reset [yes]",
        desc: "Clear saved repo memory (keeps files, git & prefs)",
        takes_arg: false,
    },
    CommandSpec {
        cmd: "/help",
        display: "/help [cmd]",
        desc: "Show commands or inspect one (e.g. /help reset)",
        takes_arg: true,
    },
    CommandSpec {
        cmd: "/quit",
        display: "/quit",
        desc: "Exit interactive session",
        takes_arg: false,
    },
];

/// Computes live autocomplete hints for a slash command or its current argument token.
/// Returns empty when the user is typing normal chat text (does not start with `/`).
pub fn compute_hints(input: &str, ctx: &HintContext) -> Vec<HintItem> {
    if !input.starts_with('/') {
        return Vec::new();
    }

    // Check if the user has moved past the command name into argument position.
    if let Some(space_idx) = input.find(char::is_whitespace) {
        let cmd = input[..space_idx].to_ascii_lowercase();
        let after = &input[space_idx..];
        let trimmed_after = after.trim_start();
        // Only suggest for the first argument token unless it's `/model <lead> <dev>`.
        let arg_parts: Vec<&str> = trimmed_after.split_whitespace().collect();
        let ends_with_space = input.chars().last().is_some_and(char::is_whitespace);

        if cmd == "/model"
            && (arg_parts.len() == 2 && !ends_with_space || arg_parts.len() == 1 && ends_with_space)
        {
            let prefix = if ends_with_space {
                ""
            } else {
                arg_parts.last().copied().unwrap_or("")
            };
            return filter_simple_hints(
                &ctx.dev_models
                    .iter()
                    .map(|m| (m.as_str(), "AGY Dev model"))
                    .collect::<Vec<_>>(),
                prefix,
                false,
            );
        }

        if arg_parts.len() > 1 || (arg_parts.len() == 1 && ends_with_space) {
            return Vec::new();
        }
        let arg_prefix = if ends_with_space { "" } else { trimmed_after };

        return match cmd.as_str() {
            "/engine" => filter_simple_hints(
                &[
                    ("dual", "Pick any installed Lead + Dev AI CLI pair"),
                    ("agy-solo", "AGY-Lead (plan/RO) + AGY Dev (no Codex)"),
                    ("codex+agy", "Dual: Codex Lead + AGY Dev"),
                    ("claude+agy", "Dual: Claude Code Lead + AGY Dev"),
                    ("gemini+agy", "Dual: Gemini CLI Lead + AGY Dev"),
                    ("codex+claude", "Dual: Codex Lead + Claude Code Dev"),
                    ("no-codex", "Saved plan JSON + Dev CLI only"),
                ],
                arg_prefix,
                false,
            ),
            "/access" | "/permissions" => filter_simple_hints(
                &[
                    ("read-only", "Strict read-only (--mode plan --sandbox)"),
                    ("edit", "Enable sandboxed file edits (asks confirmation)"),
                    (
                        "auto",
                        "Enable sandboxed edits + local commands (asks confirmation)",
                    ),
                    (
                        "full",
                        "Lead-delegated auto-approvals (session-only · confirms once)",
                    ),
                ],
                arg_prefix,
                false,
            ),
            "/readonly" | "/ro" => filter_simple_hints(
                &[
                    ("on", "Lock to strict read-only mode"),
                    ("off", "Unlock sandboxed edit mode (asks confirmation)"),
                    ("auto", "Unlock sandboxed edits + local commands (confirms)"),
                    (
                        "full",
                        "Delegate approvals to Lead (session-only · confirms once)",
                    ),
                ],
                arg_prefix,
                false,
            ),
            "/model" | "/models" | "/lead-model" => {
                let pairs: Vec<(&str, &str)> = ctx
                    .lead_models
                    .iter()
                    .map(|m| (m.as_str(), "Lead model"))
                    .collect();
                filter_simple_hints(&pairs, arg_prefix, cmd == "/model")
            }
            "/dev-model" => {
                let pairs: Vec<(&str, &str)> = ctx
                    .dev_models
                    .iter()
                    .map(|m| (m.as_str(), "AGY Dev model"))
                    .collect();
                filter_simple_hints(&pairs, arg_prefix, false)
            }
            "/lead-effort" => filter_simple_hints(
                &[
                    ("none", "Minimal/no extra reasoning"),
                    ("low", "Fast & low token usage"),
                    ("medium", "Balanced quality & speed"),
                    ("high", "Deeper review & planning"),
                    ("xhigh", "Extra deep reasoning"),
                    ("max", "Maximum reasoning effort"),
                ],
                arg_prefix,
                false,
            ),
            "/dev-effort" => filter_simple_hints(
                &[
                    ("none", "Minimal/no extra reasoning"),
                    ("low", "Fast & low token usage"),
                    ("medium", "Balanced implementation (recommended)"),
                    ("high", "Thorough complex changes"),
                    ("xhigh", "Deep reasoning (slower · more quota)"),
                    ("max", "Maximum reasoning (slowest · highest quota)"),
                ],
                arg_prefix,
                false,
            ),
            "/verify" | "/test" | "/checks" => filter_simple_hints(
                &[
                    ("run", "Run checks immediately without prompting"),
                    ("clear", "Clear cached verification snapshot"),
                ],
                arg_prefix,
                false,
            ),
            "/dev" | "/serve" | "/servers" => filter_simple_hints(
                &[
                    ("status", "Show detected & running background dev servers"),
                    ("start", "Start a background dev server (asks confirmation)"),
                    ("stop", "Stop one or all running dev servers cleanly"),
                    ("logs", "Show recent redacted log lines for a service"),
                    (
                        "popout",
                        "Open a separate terminal tailing a service's live logs",
                    ),
                ],
                arg_prefix,
                true,
            ),
            "/memory" | "/mem" => filter_simple_hints(
                &[
                    ("search", "Search saved repo turns with local BM25"),
                    ("clear", "Clear saved repo memory (same as /reset)"),
                ],
                arg_prefix,
                true,
            ),
            "/skill" => {
                let mut pairs: Vec<(&str, &str)> = vec![
                    ("search", "Search local skills (--online for skills.sh)"),
                    ("import", "Import SKILL.md from ~/.agents & ~/.gemini"),
                    ("install", "Install .md / SKILL.md / https:// / owner/repo"),
                    ("show", "Preview full metadata & body of a skill"),
                    ("enable", "Enable a skill for Lead routing (saved)"),
                    ("disable", "Hide a skill from Lead completely (saved)"),
                    ("mode", "Switch Lead routing: auto | manual"),
                    ("new", "Create a custom skill template"),
                    ("remove", "Uninstall a user or repo skill file"),
                    ("off", "Detach pinned skill"),
                ];
                for s in &ctx.skill_ids {
                    pairs.push((s.as_str(), "Pin skill pack (or run goal)"));
                }
                filter_simple_hints(&pairs, arg_prefix, true)
            }
            "/approvals" | "/approval" => filter_simple_hints(
                &[
                    ("ask", "Owner confirms --mode auto retries"),
                    ("codex", "Lead approves bounded sandboxed retries"),
                    ("deny", "Never retry denied actions"),
                ],
                arg_prefix,
                false,
            ),
            "/rounds" | "/round" | "/discuss" => filter_simple_hints(
                &[
                    ("1", "Quick 1-round review"),
                    ("2", "2-round follow-up debate"),
                    ("3", "Balanced 3-round debate"),
                    ("4", "Deep 4-round debate"),
                    ("5", "Maximum 5-round debate"),
                ],
                arg_prefix,
                cmd == "/discuss",
            ),
            "/timeout" => filter_simple_hints(
                &[
                    ("120", "2 min (fast small repos)"),
                    ("240", "4 min (default balanced)"),
                    ("360", "6 min (large monorepos)"),
                    ("600", "10 min (deep full audits)"),
                ],
                arg_prefix,
                false,
            ),
            "/concurrency" | "/parallel-agents" => filter_simple_hints(
                &[
                    ("1", "Sequential (lowest rate-limit risk)"),
                    ("2", "2 parallel waves (gentle)"),
                    ("3", "3 parallel waves (default)"),
                    ("4", "4 parallel waves (fast)"),
                    ("6", "All 6 at once (high load)"),
                ],
                arg_prefix,
                false,
            ),
            "/exec" | "/commit" | "/qa-gate" | "/parallel" | "/fail-fast" | "/show-quota" => {
                filter_simple_hints(
                    &[("on", "Enable setting"), ("off", "Disable setting")],
                    arg_prefix,
                    false,
                )
            }
            "/doctor" | "/limit" | "/limits" => filter_simple_hints(
                &[("live", "Query live `agy usage` quota")],
                arg_prefix,
                false,
            ),
            "/config" | "/setup" | "/customize" | "/settings" => filter_simple_hints(
                &[("reset", "Reset saved repo preferences (keeps git & chat)")],
                arg_prefix,
                false,
            ),
            "/help" | "/h" | "/?" => {
                let pairs: Vec<(&str, &str)> = COMMANDS
                    .iter()
                    .map(|c| (c.cmd.trim_start_matches('/'), c.desc))
                    .collect();
                filter_simple_hints(&pairs, arg_prefix, false)
            }
            _ => Vec::new(),
        };
    }

    let query = input.to_ascii_lowercase();
    let mut prefix_matches = Vec::new();
    let mut substr_matches = Vec::new();
    for spec in COMMANDS {
        if spec.cmd.starts_with(&query) {
            prefix_matches.push(HintItem {
                insert: spec.cmd.to_string(),
                display: spec.display.to_string(),
                desc: spec.desc.to_string(),
                append_space: spec.takes_arg,
            });
        } else if spec.cmd.contains(&query[1..])
            || spec.desc.to_ascii_lowercase().contains(&query[1..])
        {
            substr_matches.push(HintItem {
                insert: spec.cmd.to_string(),
                display: spec.display.to_string(),
                desc: spec.desc.to_string(),
                append_space: spec.takes_arg,
            });
        }
    }
    prefix_matches.extend(substr_matches);
    prefix_matches.truncate(MAX_VISIBLE_HINTS);
    prefix_matches
}

fn filter_simple_hints(
    options: &[(&str, &str)],
    prefix: &str,
    append_space: bool,
) -> Vec<HintItem> {
    let q = prefix.to_ascii_lowercase();
    let mut prefix_hits = Vec::new();
    let mut substr_hits = Vec::new();
    for (val, desc) in options {
        let low = val.to_ascii_lowercase();
        if q.is_empty() || low.starts_with(&q) {
            prefix_hits.push(HintItem {
                insert: (*val).to_string(),
                display: (*val).to_string(),
                desc: (*desc).to_string(),
                append_space,
            });
        } else if low.contains(&q) || desc.to_ascii_lowercase().contains(&q) {
            substr_hits.push(HintItem {
                insert: (*val).to_string(),
                display: (*val).to_string(),
                desc: (*desc).to_string(),
                append_space,
            });
        }
    }
    prefix_hits.extend(substr_hits);
    prefix_hits.truncate(MAX_VISIBLE_HINTS);
    prefix_hits
}

/// Applies the selected hint completion to the current input buffer.
pub fn apply_hint_completion(input: &str, hint: &HintItem) -> String {
    if let Some(space_idx) = input.find(char::is_whitespace) {
        let after = &input[space_idx..];
        let trimmed_after = after.trim_start();
        let leading_spaces = after.len() - trimmed_after.len();
        let keep_end = if input.chars().last().is_some_and(char::is_whitespace) {
            input.len()
        } else if let Some(last_ws) = trimmed_after.rfind(char::is_whitespace) {
            space_idx + leading_spaces + last_ws + 1
        } else {
            space_idx + leading_spaces
        };
        let mut out = format!("{}{}", &input[..keep_end], hint.insert);
        if hint.append_space {
            out.push(' ');
        }
        out
    } else {
        let mut out = hint.insert.clone();
        if hint.append_space {
            out.push(' ');
        }
        out
    }
}

/// Reads one line with real-time slash-command hint dropdowns and Tab completion on TTYs.
/// Falls back cleanly to standard `read_line` when stdin/stdout are piped (non-TTY).
pub fn read_line_with_hints(
    prompt: &str,
    ctx: &HintContext,
    history: &[String],
    ui: Ui,
) -> Result<LineInput, RunnerError> {
    #[cfg(unix)]
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return read_line_raw_tty(prompt, ctx, history, ui);
    }

    #[cfg(not(unix))]
    let _ = (ctx, history, ui);

    print!("{prompt}");
    io::stdout()
        .flush()
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("flush stdout: {e}")))?;
    let mut line = String::new();
    let n = io::stdin()
        .read_line(&mut line)
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("read stdin: {e}")))?;
    if n == 0 {
        println!();
        return Ok(LineInput::Eof);
    }
    Ok(LineInput::Line(
        line.trim_end_matches(['\r', '\n']).to_string(),
    ))
}

#[cfg(unix)]
struct RawModeGuard {
    fd: i32,
    original: libc::termios,
}

#[cfg(unix)]
impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        let fd = io::stdin().as_raw_fd();
        let mut orig = MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(fd, orig.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = unsafe { orig.assume_init() };
        let mut raw = original;
        // Disable canonical mode, echo, and ISIG so arrows/Tab/Ctrl+C are handled cleanly.
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, original })
    }
}

#[cfg(unix)]
impl Drop for RawModeGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.original);
        }
    }
}

#[cfg(unix)]
fn read_line_raw_tty(
    prompt: &str,
    ctx: &HintContext,
    history: &[String],
    ui: Ui,
) -> Result<LineInput, RunnerError> {
    let _guard = RawModeGuard::enter()
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("enter raw TTY mode: {e}")))?;

    let mut chars: Vec<char> = Vec::new();
    let mut cursor: usize = 0;
    let mut selected_hint: usize = 0;
    let mut hints_dismissed = false;
    let mut rendered_hint_lines: usize = 0;
    let mut prev_cursor_row: usize = 0;
    let mut hist_pos: Option<usize> = None;
    let mut draft_before_hist: Vec<char> = Vec::new();
    let prompt_width = visible_len(prompt);

    let fd = io::stdin().as_raw_fd();
    let mut stdout = io::stdout();

    let render = |out: &mut io::Stdout,
                  buf: &[char],
                  cur: usize,
                  hints: &[HintItem],
                  sel: usize,
                  prev_row: &mut usize,
                  prev_lines: &mut usize|
     -> io::Result<()> {
        let cols = real_term_cols(ui.term_width);
        // Move back up to row 0 of the prompt (handles soft-wrapped multi-line input!)
        // and clear everything from there to the end of the screen.
        if *prev_row > 0 {
            write!(out, "\x1b[{}A", *prev_row)?;
        }
        let line_text: String = buf.iter().collect();
        write!(out, "\r\x1b[J{prompt}{line_text}")?;

        let cur_text_width: usize = buf.iter().take(cur).map(|&c| char_width(c)).sum();
        let total_text_width: usize = buf.iter().map(|&c| char_width(c)).sum();
        let (end_row, cur_row, cur_col) =
            compute_wrap_coords(cols, prompt_width, cur_text_width, total_text_width);

        if !hints.is_empty() {
            // Strictly keep each hint row below `cols` so hint rows never soft-wrap.
            let header_text = truncate_plain(
                "Commands  (Tab complete · ↑/↓ select · Esc hide)",
                cols.saturating_sub(6),
            );
            write!(out, "\r\n  {} {}", ui.brand("▸"), ui.dim(&header_text))?;
            let label_w = 24.min(cols.saturating_sub(8));
            let max_desc = cols.saturating_sub(label_w + 8).max(8);
            for (idx, h) in hints.iter().enumerate() {
                let marker = if idx == sel {
                    ui.brand("❯")
                } else {
                    ui.dim(" ")
                };
                let label = if idx == sel {
                    ui.white(&format!(
                        "{:<label_w$}",
                        truncate_plain(&h.display, label_w)
                    ))
                } else {
                    ui.fg(&format!(
                        "{:<label_w$}",
                        truncate_plain(&h.display, label_w)
                    ))
                };
                let desc = if idx == sel {
                    ui.fg(&truncate_plain(&h.desc, max_desc))
                } else {
                    ui.muted(&truncate_plain(&h.desc, max_desc))
                };
                write!(out, "\r\n  {marker} {label} {desc}")?;
            }
            // Move cursor back up from the last hint row to `end_row` of the input (header + hints).
            let hint_rows = hints.len() + 1;
            write!(out, "\x1b[{hint_rows}A")?;
            *prev_lines = hint_rows;
        } else {
            *prev_lines = 0;
        }

        let up_to_cur = end_row.saturating_sub(cur_row);
        if up_to_cur > 0 {
            write!(out, "\x1b[{up_to_cur}A")?;
        }
        // Place cursor at the exact column (1-indexed).
        write!(out, "\r\x1b[{cur_col}G")?;
        *prev_row = cur_row;
        out.flush()
    };

    let current_hints = |buf: &[char], dismissed: bool| -> Vec<HintItem> {
        if dismissed {
            return Vec::new();
        }
        let s: String = buf.iter().collect();
        compute_hints(&s, ctx)
    };

    let hints = current_hints(&chars, hints_dismissed);
    render(
        &mut stdout,
        &chars,
        cursor,
        &hints,
        selected_hint,
        &mut prev_cursor_row,
        &mut rendered_hint_lines,
    )
    .map_err(|e| RunnerError::new(StopKind::IoError, format!("render prompt: {e}")))?;

    loop {
        let Some(first_byte) = read_raw_byte(fd)
            .map_err(|e| RunnerError::new(StopKind::IoError, format!("read tty byte: {e}")))?
        else {
            clear_hints(
                &mut stdout,
                prompt,
                &chars,
                prev_cursor_row,
                rendered_hint_lines,
            );
            println!();
            return Ok(LineInput::Eof);
        };
        match first_byte {
            // Enter
            b'\r' | b'\n' => {
                clear_hints(
                    &mut stdout,
                    prompt,
                    &chars,
                    prev_cursor_row,
                    rendered_hint_lines,
                );
                write!(stdout, "\r\n").ok();
                stdout.flush().ok();
                return Ok(LineInput::Line(chars.into_iter().collect()));
            }
            // Ctrl+C
            0x03 => {
                clear_hints(
                    &mut stdout,
                    prompt,
                    &chars,
                    prev_cursor_row,
                    rendered_hint_lines,
                );
                write!(stdout, "^C\r\n").ok();
                stdout.flush().ok();
                return Ok(LineInput::Interrupted);
            }
            // Ctrl+D
            0x04 => {
                if chars.is_empty() {
                    clear_hints(
                        &mut stdout,
                        prompt,
                        &chars,
                        prev_cursor_row,
                        rendered_hint_lines,
                    );
                    write!(stdout, "\r\n").ok();
                    stdout.flush().ok();
                    return Ok(LineInput::Eof);
                }
                if cursor < chars.len() {
                    chars.remove(cursor);
                }
            }
            // Tab -> autocomplete selected hint
            b'\t' => {
                let s: String = chars.iter().collect();
                let h = compute_hints(&s, ctx);
                if let Some(chosen) = h.get(selected_hint).or_else(|| h.first()) {
                    let completed = apply_hint_completion(&s, chosen);
                    chars = completed.chars().collect();
                    cursor = chars.len();
                    selected_hint = 0;
                    hints_dismissed = false;
                }
            }
            // Backspace
            0x7f | 0x08 => {
                if cursor > 0 {
                    cursor -= 1;
                    chars.remove(cursor);
                    selected_hint = 0;
                    hints_dismissed = false;
                    hist_pos = None;
                }
            }
            // Ctrl+A (Home)
            0x01 => cursor = 0,
            // Ctrl+E (End)
            0x05 => cursor = chars.len(),
            // Ctrl+U (Clear before cursor)
            0x15 => {
                chars.drain(..cursor);
                cursor = 0;
                selected_hint = 0;
                hints_dismissed = false;
            }
            // Ctrl+W (Delete previous word)
            0x17 => {
                while cursor > 0 && chars[cursor - 1].is_whitespace() {
                    cursor -= 1;
                    chars.remove(cursor);
                }
                while cursor > 0 && !chars[cursor - 1].is_whitespace() {
                    cursor -= 1;
                    chars.remove(cursor);
                }
                selected_hint = 0;
                hints_dismissed = false;
            }
            // Escape sequence (CSI `ESC [` or SS3 `ESC O` arrows / Delete / Home / End) or bare Esc
            0x1b => {
                if let Some(key) = read_escape_key(fd) {
                    match key {
                        EscKey::Up => {
                            let h = current_hints(&chars, hints_dismissed);
                            if !h.is_empty() {
                                selected_hint = if selected_hint == 0 {
                                    h.len() - 1
                                } else {
                                    selected_hint - 1
                                };
                            } else if !history.is_empty() {
                                let next = match hist_pos {
                                    None => {
                                        draft_before_hist = chars.clone();
                                        history.len() - 1
                                    }
                                    Some(0) => 0,
                                    Some(p) => p - 1,
                                };
                                hist_pos = Some(next);
                                chars = history[next].chars().collect();
                                cursor = chars.len();
                            }
                        }
                        EscKey::Down => {
                            let h = current_hints(&chars, hints_dismissed);
                            if !h.is_empty() {
                                selected_hint = (selected_hint + 1) % h.len();
                            } else if let Some(p) = hist_pos {
                                if p + 1 < history.len() {
                                    hist_pos = Some(p + 1);
                                    chars = history[p + 1].chars().collect();
                                } else {
                                    hist_pos = None;
                                    chars = draft_before_hist.clone();
                                }
                                cursor = chars.len();
                            }
                        }
                        EscKey::Right => {
                            if cursor < chars.len() {
                                cursor += 1;
                            } else {
                                let s: String = chars.iter().collect();
                                let h = current_hints(&chars, hints_dismissed);
                                if let Some(chosen) = h.get(selected_hint) {
                                    let completed = apply_hint_completion(&s, chosen);
                                    chars = completed.chars().collect();
                                    cursor = chars.len();
                                    selected_hint = 0;
                                }
                            }
                        }
                        EscKey::Left => {
                            cursor = cursor.saturating_sub(1);
                        }
                        EscKey::Home => cursor = 0,
                        EscKey::End => cursor = chars.len(),
                        EscKey::Delete => {
                            if cursor < chars.len() {
                                chars.remove(cursor);
                            }
                        }
                        EscKey::Unknown => {}
                    }
                } else {
                    hints_dismissed = true;
                }
            }
            // Regular printable byte (or start of UTF-8 sequence)
            b if b >= 0x20 => {
                let mut utf8 = vec![b];
                let expected = if b < 0x80 {
                    1
                } else if b & 0xE0 == 0xC0 {
                    2
                } else if b & 0xF0 == 0xE0 {
                    3
                } else {
                    4
                };
                while utf8.len() < expected {
                    if let Ok(Some(next)) = read_raw_byte(fd) {
                        utf8.push(next);
                    } else {
                        break;
                    }
                }
                if let Ok(s) = std::str::from_utf8(&utf8) {
                    for ch in s.chars() {
                        chars.insert(cursor, ch);
                        cursor += 1;
                    }
                    selected_hint = 0;
                    hints_dismissed = false;
                    hist_pos = None;
                }
            }
            _ => {}
        }

        let hints = current_hints(&chars, hints_dismissed);
        if !hints.is_empty() && selected_hint >= hints.len() {
            selected_hint = 0;
        }
        render(
            &mut stdout,
            &chars,
            cursor,
            &hints,
            selected_hint,
            &mut prev_cursor_row,
            &mut rendered_hint_lines,
        )
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("render prompt: {e}")))?;
    }
}

#[cfg(unix)]
fn real_term_cols(fallback: usize) -> usize {
    let mut ws = MaybeUninit::<libc::winsize>::zeroed();
    let rc = unsafe { libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, ws.as_mut_ptr()) };
    if rc == 0 {
        let cols = unsafe { ws.assume_init() }.ws_col as usize;
        if cols >= 20 {
            return cols;
        }
    }
    if let Ok(v) = std::env::var("COLUMNS")
        && let Ok(cols) = v.parse::<usize>()
        && cols >= 20
    {
        return cols;
    }
    fallback.max(20)
}

#[cfg(unix)]
fn char_width(ch: char) -> usize {
    if ch.is_control() {
        0
    } else if matches!(ch as u32,
        0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 |
        0xF900..=0xFAFF | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F |
        0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF
    ) {
        2
    } else {
        1
    }
}

/// Computes `(end_row, cursor_row, cursor_col_1based)` relative to the prompt's starting row
/// for terminals with standard auto-margin deferred wrap (`xenl`).
pub fn compute_wrap_coords(
    term_cols: usize,
    prompt_width: usize,
    cursor_text_width: usize,
    total_text_width: usize,
) -> (usize, usize, usize) {
    let cols = term_cols.max(1);
    let end_abs = prompt_width + total_text_width;
    let cur_abs = prompt_width + cursor_text_width;
    let end_row = if end_abs == 0 {
        0
    } else {
        (end_abs - 1) / cols
    };
    let is_at_end = cursor_text_width == total_text_width;
    let (cur_row, cur_col) = if cur_abs == 0 {
        (0, 1)
    } else if is_at_end && cur_abs.is_multiple_of(cols) {
        ((cur_abs - 1) / cols, cols)
    } else {
        (cur_abs / cols, cur_abs % cols + 1)
    };
    (end_row, cur_row, cur_col)
}

#[cfg(unix)]
fn clear_hints(
    out: &mut io::Stdout,
    prompt: &str,
    chars: &[char],
    prev_cursor_row: usize,
    _prev_lines: usize,
) {
    if prev_cursor_row > 0 {
        write!(out, "\x1b[{prev_cursor_row}A").ok();
    }
    let text: String = chars.iter().collect();
    write!(out, "\r\x1b[J{prompt}{text}").ok();
    out.flush().ok();
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscKey {
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Delete,
    Unknown,
}

/// Reads exactly 1 unbuffered byte directly from the kernel fd (avoids `BufReader`/`StdinLock`
/// buffering mismatch with `poll()` that causes arrow keys to print `[B[A[D[C`).
#[cfg(unix)]
fn read_raw_byte(fd: i32) -> io::Result<Option<u8>> {
    let mut b = 0u8;
    loop {
        let rc = unsafe { libc::read(fd, (&mut b as *mut u8).cast::<libc::c_void>(), 1) };
        if rc == 1 {
            return Ok(Some(b));
        }
        if rc == 0 {
            return Ok(None);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Parses a CSI (`ESC [ ...`) or SS3 (`ESC O ...`) sequence directly from the raw fd.
/// Returns `None` if no follow-up byte arrives within 40ms (i.e. bare `Esc` press).
#[cfg(unix)]
fn read_escape_key(fd: i32) -> Option<EscKey> {
    if !poll_readable(fd, 40) {
        return None;
    }
    let b1 = read_raw_byte(fd).ok().flatten()?;
    match b1 {
        b'[' => {
            // Read CSI parameter bytes until final byte in 0x40..=0x7E.
            let mut params = Vec::with_capacity(8);
            for _ in 0..12 {
                if !poll_readable(fd, 40) {
                    return Some(EscKey::Unknown);
                }
                let b = read_raw_byte(fd).ok().flatten()?;
                if (0x40..=0x7e).contains(&b) {
                    return Some(parse_csi_final(&params, b));
                }
                params.push(b);
            }
            Some(EscKey::Unknown)
        }
        b'O' => {
            if !poll_readable(fd, 40) {
                return Some(EscKey::Unknown);
            }
            let b = read_raw_byte(fd).ok().flatten()?;
            Some(match b {
                b'A' => EscKey::Up,
                b'B' => EscKey::Down,
                b'C' => EscKey::Right,
                b'D' => EscKey::Left,
                b'H' => EscKey::Home,
                b'F' => EscKey::End,
                _ => EscKey::Unknown,
            })
        }
        _ => Some(EscKey::Unknown),
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
fn parse_csi_final(params: &[u8], final_byte: u8) -> EscKey {
    match final_byte {
        b'A' => EscKey::Up,
        b'B' => EscKey::Down,
        b'C' => EscKey::Right,
        b'D' => EscKey::Left,
        b'H' => EscKey::Home,
        b'F' => EscKey::End,
        b'~' => match params.first().copied() {
            Some(b'1') | Some(b'7') => EscKey::Home,
            Some(b'3') => EscKey::Delete,
            Some(b'4') | Some(b'8') => EscKey::End,
            _ => EscKey::Unknown,
        },
        _ => EscKey::Unknown,
    }
}

#[cfg(unix)]
fn poll_readable(fd: i32, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    rc > 0 && (pfd.revents & libc::POLLIN) != 0
}

#[cfg(unix)]
fn truncate_plain(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ctx() -> HintContext {
        HintContext {
            skill_ids: vec![
                "security-audit".to_string(),
                "tdd-feature".to_string(),
                "bug-hunt".to_string(),
            ],
            lead_models: vec!["gpt-6.1-terra".to_string(), "gpt-6.2-sol".to_string()],
            dev_models: vec!["gemini-helium".to_string(), "gemini-neon".to_string()],
        }
    }

    #[test]
    fn hints_empty_for_plain_chat() {
        assert!(compute_hints("hello codex", &sample_ctx()).is_empty());
        assert!(compute_hints("", &sample_ctx()).is_empty());
    }

    #[test]
    fn hints_filter_by_slash_prefix() {
        let root = compute_hints("/", &sample_ctx());
        assert_eq!(root.len(), MAX_VISIBLE_HINTS);
        assert!(root.iter().any(|h| h.insert == "/model"));

        let m_hits = compute_hints("/m", &sample_ctx());
        assert!(m_hits.iter().any(|h| h.insert == "/model"));

        let sk_hits = compute_hints("/sk", &sample_ctx());
        let inserts: Vec<&str> = sk_hits.iter().map(|h| h.insert.as_str()).collect();
        assert!(inserts.contains(&"/skill"));
        assert!(inserts.contains(&"/skills"));
    }

    #[test]
    fn hints_complete_skill_engine_and_model_args() {
        let ctx = sample_ctx();
        let eng = compute_hints("/engine a", &ctx);
        assert_eq!(eng[0].insert, "agy-solo");

        let sk = compute_hints("/skill sec", &ctx);
        assert_eq!(sk[0].insert, "security-audit");

        let dev = compute_hints("/dev-model neo", &ctx);
        assert_eq!(dev[0].insert, "gemini-neon");

        let second_model = compute_hints("/model gpt-6.1-terra h", &ctx);
        assert_eq!(second_model[0].insert, "gemini-helium");
    }

    #[test]
    fn apply_completion_adds_space_when_arg_expected() {
        let ctx = sample_ctx();
        let model_hint = compute_hints("/mo", &ctx)
            .into_iter()
            .find(|h| h.insert == "/model")
            .unwrap();
        assert_eq!(apply_hint_completion("/mo", &model_hint), "/model ");

        let quit_hint = compute_hints("/qu", &ctx)
            .into_iter()
            .find(|h| h.insert == "/quit")
            .unwrap();
        assert_eq!(apply_hint_completion("/qu", &quit_hint), "/quit");

        assert_eq!(parse_csi_final(b"", b'A'), EscKey::Up);
        assert_eq!(parse_csi_final(b"", b'B'), EscKey::Down);
        assert_eq!(parse_csi_final(b"1;5", b'C'), EscKey::Right);
        assert_eq!(parse_csi_final(b"3", b'~'), EscKey::Delete);
        assert_eq!(parse_csi_final(b"1", b'~'), EscKey::Home);

        let eng_hint = compute_hints("/engine ag", &ctx)[0].clone();
        assert_eq!(
            apply_hint_completion("/engine ag", &eng_hint),
            "/engine agy-solo"
        );

        let second_hint = compute_hints("/model gpt-6.1-terra neo", &ctx)[0].clone();
        assert_eq!(
            apply_hint_completion("/model gpt-6.1-terra neo", &second_hint),
            "/model gpt-6.1-terra gemini-neon"
        );
    }

    #[test]
    fn compute_wrap_coords_handles_multiline_and_exact_boundary() {
        // Single line: prompt=16, text=10, cols=80 -> end_row=0, cur_row=0, col=27
        assert_eq!(compute_wrap_coords(80, 16, 10, 10), (0, 0, 27));
        // Exact right margin at end of text (deferred wrap stays on row 0 col 80)
        assert_eq!(compute_wrap_coords(80, 16, 64, 64), (0, 0, 80));
        // Multi-line wrap: prompt=16, text=200 (abs=216), cursor at end -> row 2, col 57
        assert_eq!(compute_wrap_coords(80, 16, 200, 200), (2, 2, 57));
        // Multi-line wrap with cursor back on row 0
        assert_eq!(compute_wrap_coords(80, 16, 5, 200), (2, 0, 22));
        // Multi-line wrap with cursor exactly at start of row 1 (abs=80, not at end)
        assert_eq!(compute_wrap_coords(80, 16, 64, 200), (2, 1, 1));
    }
}
