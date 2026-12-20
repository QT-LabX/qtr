use crate::ui::{Tone, Ui};

pub(super) fn print_help(ui: Ui) {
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

pub(super) fn print_command_guide(raw_cmd: &str, ui: Ui) {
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
