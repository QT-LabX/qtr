<div align="center">

# `qtr` — QT LabX Relay

**Bounded, Multi-Engine AI CLI Coordinator written in Rust**

Coordinate a **read-only Technical Lead** and **sandboxed Developer / parallel sub-agents** across any Git repository — with **3-tier local BM25 memory**, **skill packs**, **background dev server supervision**, and **strict Rust-enforced verification**.

[![CI](https://github.com/QT-LabX/qtr/actions/workflows/ci.yml/badge.svg)](https://github.com/QT-LabX/qtr/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-dc2626.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-f97316.svg)](Cargo.toml)
[![Version](https://img.shields.io/badge/Release-v0.13.0-ffffff.svg)](CHANGELOG.md)

[Quickstart](#-quickstart-linux--fedora) • [Architecture](#-system-architecture) • [Access Ladder](#-4-level-access--safety-ladder) • [Slash Commands](#-interactive-slash-commands) • [Safety Model](#-safety-model) • [Contributing](CONTRIBUTING.md)

</div>

---

> **Independent Open-Source Project:** `qtr` (`qtlabx-relay`) is built and maintained by **[QT LabX](https://qtlabx.com)**. It is not affiliated with, endorsed by, or maintained by OpenAI, Google, or Anthropic. It coordinates external AI CLIs you already have installed as isolated sibling processes — without nesting sandboxes, controlling desktop apps, or bypassing approvals.

---

## Why `qtr`?

Single-agent coding sessions tend to mix planning, coding, and self-review inside one long context window — burning tokens, drifting outside scope, and claiming tests passed without real proof.

`qtr` solves this with **hard separation of duties enforced by Rust**:

| Pillar | How `qtr` does it |
| :--- | :--- |
| **Multi-CLI Auto-Discovery** | Scans installed `agy`, `codex`, `claude` (Claude Code), and `gemini` (Gemini CLI) via read-only `--version` probes. Mix any Lead + Dev pair (`/engine claude+agy`, `/engine dual`, `/engine agy-solo`). |
| **Parallel Sub-Agent Debates** | Bounded 1–5 round technical reviews with up to 6 specialist AGY sub-agents (`max 3` parallel waves, `--conversation` resume across rounds, `240s` timeout protection). |
| **3-Tier Local BM25 Memory** | Remembers prior sessions per repository in `~/.local/state/qtr/<repo-hash>/memory.json` (`0600`) with a **strict ~800-token prompt budget** and **zero extra LLM calls** — only forgets when you run `/reset`. |
| **4-Level Access Ladder** | Starts strictly `read-only`. Upgrade with explicit confirmation to `edit`, `auto`, or session-only Lead-delegated `full` — while `--sandbox` **always** stays ON. |
| **Background Dev Supervisor** | `/dev` spawns repo-detected dev servers (`frontend`, `backend`, `dev`) in isolated `setsid` process groups, probes live URLs/ports, redacts logs, supports Fedora terminal log pop-out, and auto-stops everything on `/quit`. |
| **Rust Verification Gate** | Every milestone edit is verified by Rust (`git status --porcelain=v1 -z -uall` scope check + owner-approved check exit codes + `ledger.json` anti-creep memory) before Lead reviews it. |

---

## System Architecture

```mermaid
flowchart LR
    Owner(["Owner / Terminal"])

    subgraph QTR["qtr · Rust Coordinator (Zero Shell Interpolation)"]
        Shell["Interactive Shell & Live / Palette"]
        Memory["3-Tier Local BM25 Memory\n(~800 tok cap · memory.json)"]
        Verify["Scope & Check Gate\n(argv arrays + ledger.json)"]
        DevSup["Background Dev Supervisor\n(setsid · URL probe · redacted logs)"]
    end

    subgraph Lead["Read-Only Technical Lead"]
        Codex["Codex CLI\n--sandbox read-only"]
        AgyLead["AGY-Lead\n--mode plan --sandbox"]
        ClaudeLead["Claude Code\n--permission-mode plan"]
        GeminiLead["Gemini CLI\n--sandbox"]
    end

    subgraph Workers["Sandboxed Developer & Sub-Agents"]
        AgyDev["AGY Dev / Sub-Agents\n--sandbox (plan | accept-edits | auto)"]
        ClaudeDev["Claude Dev\n--permission-mode acceptEdits"]
        GeminiDev["Gemini Dev\n--sandbox"]
    end

    Repo[("Target Git Worktree\n(Any Repo Path)")]
    BgServers(["Live Local Dev Servers\nlocalhost:3000 / 3001"])

    Owner <--> Shell
    Shell <--> Memory
    Shell <--> Lead
    Shell --> Verify
    Shell <--> DevSup
    DevSup <--> BgServers
    Lead -. "bounded plans / briefs / review" .-> Shell
    Shell <--> Workers
    Workers --> Repo
    Verify --> Repo
```

---

## Bounded Milestone Lifecycle (`qtr run` / `/run`)

```mermaid
sequenceDiagram
    autonumber
    actor Owner
    participant QTR as qtr (Rust Coordinator)
    participant Lead as Read-Only Lead (Codex / AGY-L / Claude / Gemini)
    participant Dev as Sandboxed Dev (AGY / Claude / Gemini)

    Owner->>QTR: Approve roadmap.toml & run milestone
    QTR->>QTR: Git preflight (branch, HEAD, clean tree) + 0600 lockfile
    QTR->>Lead: Request bounded plan (JSON schema)
    Lead-->>QTR: milestone_id + rationale (validated against queue)
    QTR->>Dev: Dispatch 1 milestone + allowed_paths + checks
    Dev-->>QTR: Edits inside workspace + strict JSON report
    QTR->>QTR: Verify git porcelain scope + run owner-approved check argv(s)
    opt --qa-gate enabled
        QTR->>Dev: Fresh isolated read-only QA diff audit
        Dev-->>QTR: QA verdict + findings
    end
    QTR->>Lead: Send bounded evidence packet (changed paths, diff stat, check exits)
    alt ACCEPT
        Lead-->>QTR: ACCEPT + next_milestone_id
        QTR->>QTR: Optional local-only commit (--commit-accepted, never git push)
    else REVISE (bounded corrections + ledger.json)
        Lead-->>QTR: REVISE + revision_instructions
        QTR->>Dev: Resume via --conversation + prior ledger facts
    else BLOCKED
        Lead-->>QTR: BLOCKED + reason
        QTR-->>Owner: Save checkpoint & stop cleanly
    end
```

---

## 3-Tier Local BM25 Memory Engine

Instead of dumping unbounded conversation logs into every prompt, `qtr` runs a **pure-Rust 3-tier memory engine** (`src/memory.rs`) stored per repository under `~/.local/state/qtr/<repo-hash>/memory.json` (`0600`, secret-redacted, atomic writes):

```mermaid
flowchart TD
    Query["Current Owner Message"] --> Engine["Rust Local Memory Assembler\n(Hard Cap: ~800 tokens / 3,200 chars · 0 LLM Calls)"]
    T1["Tier 1 · Hot Window\nLast 4 turns (exact continuity)"] --> Engine
    T2["Tier 2 · BM25 Lexical Recall\nTop 3 older turns (k1=1.2, b=0.75\n+ 1.5x boost for paths/symbols/IDs)"] --> Engine
    T3["Tier 3 · Rolling Compressed Digest\nUp to 24 auto-distilled 1-line highlights"] --> Engine
    Engine --> Prompt["Lead Prompt Context"]
```

- **Persists across restarts** — normal `/quit` keeps memory automatically so the Lead remembers prior audits, decisions, and test runs next time you launch `qtr`.
- **Inspect or test recall** — run `/memory` or `/memory search <keyword>` anytime.
- **Forgets only on `/reset`** — asks confirmation before deleting `memory.json` (never touches repo code, Git history, roadmaps, or `preferences.toml`).

---

## Multi-CLI Discovery & Engine Modes

`qtr` probes installed AI CLIs (`agy`, `codex`, `claude`, `gemini`) via read-only `--version` checks (zero model calls) and shows a **Detected AI CLIs** card during setup:

| Mode | Lead (Read-Only) | Developer (Sandboxed) | Switch Command |
| :--- | :--- | :--- | :--- |
| **`dual`** *(default)* | Any installed Lead (`codex`, `claude`, `gemini`, `agy`) | Any installed Dev (`agy`, `claude`, `gemini`) | `/engine dual` or `/engine claude+agy` |
| **`agy-solo`** | `agy --mode plan --sandbox` (isolated session) | `agy --sandbox` | `/engine agy-solo` |
| **`no-codex`** | Saved plan JSON | `agy` / `claude` / `gemini` (sandboxed) | `/engine no-codex` |

- **Interactive Dual Picker:** Selecting `Dual` walks through **Step 1/2 Lead CLI** and **Step 2/2 Dev CLI** and saves `lead_provider` / `dev_provider` to `<state_dir>/preferences.toml`.
- **CLI Overrides:** `--engine`, `--lead-provider`, `--dev-provider`, `--codex-bin`, `--agy-bin`, `--claude-bin`, `--gemini-bin`.

---

## 4-Level Access & Safety Ladder

Switch access anytime inside the shell via `/access` or `/readonly` (with live autocomplete hints):

| Level | Sub-Agent Flag | What It Allows | Confirmation & Persistence |
| :--- | :--- | :--- | :--- |
| **`read-only`** *(default)* | `--mode plan --sandbox` | Code/doc inspection & multi-round debates only; zero edits, zero Bash. | Safe default; `/readonly on` locks immediately. |
| **`edit`** | `--mode accept-edits --sandbox` | Create & edit files inside the repo workspace; no Bash. | Explicit `[y/N]` confirmation required; saved per repo. |
| **`auto`** | `--mode auto --sandbox` | Sandboxed file edits + local test/build commands; owner confirms `/dev` starts & retries. | Explicit `[y/N]` confirmation required; saved per repo. |
| **`full`** *(Lead-Delegated)* | `--mode auto --sandbox` | Lead can auto-approve repo-detected `/dev` starts/stops, bounded sandboxed retries, and sub-agent technical clarifications (`LEAD-APPROVED` audit lines). | Explicit `[y/N]` confirmation required; **strictly session-only** (never saved to disk; auto-locks on exit). |

> **Hard-Locked Invariants Across ALL Levels (including `full`):** `--sandbox` ALWAYS stays ON; Lead coordinator stays read-only; only repo-detected argv dev services can run; ZERO `--dangerously-*` / `--yolo` / `--trust`, ZERO `git push`, ZERO `git reset --hard`, ZERO global edits, ZERO unredacted secrets.

---

## Background Dev Server Supervisor (`/dev`)

Long-running dev servers (Vite, NestJS, Turborepo, Flutter Web, Cargo) should never block AI chat or die inside one-shot sandboxes. `qtr` includes a built-in Rust supervisor (`src/services.rs`):

- Auto-detects `package.json` (`dev`, `start:dev`, `serve`, `start`) in repo root and `apps/*`, plus Flutter & Cargo binaries.
- Launches each service in its own Unix process group (`setsid`) with live URL (`http://127.0.0.1:...`) & TCP port readiness probing.
- Streams secret-redacted logs to `<state_dir>/services/<name>.log` (2 MiB cap, `0600`).
- **Lead integration:** Ask naturally *"start the frontend and backend"* or *"close all running servers"* — Lead emits structured `start_service` / `stop_service` actions!
- **Optional terminal pop-out:** `/dev popout <name>` opens a separate Linux/Fedora terminal (`ptyxis`, `gnome-terminal`, `konsole`, `alacritty`, `kitty`, `xterm`) running read-only `tail --pid=<pid> -f <log>` that auto-closes when the service stops.
- **Zero orphan ports:** `/dev stop all` and `/quit` cleanly terminate entire process groups (`SIGTERM` → `SIGKILL`).

---

## Quickstart (Linux / Fedora)

### 1. Build & Install

```bash
git clone https://github.com/QT-LabX/qtr.git
cd qtr
cargo build --release

# Expose `qtr` on your PATH
mkdir -p "$HOME/.local/bin"
ln -sf "$(pwd)/target/release/qtr" "$HOME/.local/bin/qtr"
```

### 2. Try Zero-API Visual Demos First

Run either interactive demo inside a disposable `/tmp` repo using fake sibling CLIs (zero API calls, zero quota used):

```bash
chmod +x examples/demo.sh examples/demo-agy-solo.sh

# Dual-Engine (Codex + AGY): /doctor, /skills, /limit + 3-round looping debate
./examples/demo.sh

# AGY-Solo (100% Codex-free): doctor, 3-round security-audit debate, QA gate & QTR-REPORT.md
./examples/demo-agy-solo.sh
```

### 3. Launch in Any Git Repository

```bash
cd /path/to/your-git-repo
qtr
```

> Interactive `qtr` starts **LIVE by default** (pass `--dry-run` or type `/dry` for offline preview). Headless subcommands (`qtr run`, `qtr plan`, `qtr rollback`, `qtr limits`, `qtr doctor`) remain **dry-run by default** until you pass `--execute`.

---

## Interactive Slash Commands

Type `/` inside `qtr` for the **live autocomplete palette** (`Tab` completes, `↑`/`↓` navigates, `/help <cmd>` explains exact impact):

| Group | Command | Description |
| :--- | :--- | :--- |
| **Customize** | `/model [lead] [dev]` | Interactive model picker (`agy models` discovery + custom IDs) & 6-level effort (`none..max`) |
| | `/config [reset]` | Full interactive settings dashboard saved to `<state_dir>/preferences.toml` |
| | `/engine [mode\|a+b]` | Scan installed AI CLIs & pick Dual Lead/Dev pair (`dual`, `agy-solo`, `claude+agy`, `gemini+agy`) |
| | `/access [mode]` · `/readonly` | Switch `read-only` / `edit` / `auto` / `full` (session-only Lead-delegated) with confirmation |
| **Skills & Routing** | `/skills` | Interactive ON/OFF skill checklist & routing mode (`auto` \| `manual`) |
| | `/skill [cmd\|name]` | `search [--online]`, `import`, `install`, `show`, `enable`/`disable`, `new`, `remove`, `mode` — progressive per-sub-agent routing |
| | `/rounds` · `/timeout` · `/concurrency` | Tune debate rounds (`1–5`), sub-agent timeout (`30–900s`), and parallel waves (`1–6`) |
| **Workflow** | `/dev [status\|start\|logs\|popout\|stop]` | Manage background dev servers with URL probes, redacted logs & clean shutdown |
| | `/verify [run\|clear]` | Run repo checks directly via QTR argv arrays & attach verified results to Lead/sub-agents |
| | `/discuss [N] [topic]` | Launch bounded 1–5 round parallel AGY sub-agent debate (`--conversation` resume) |
| | `/plan [goal]` | Interactive read-only Lead Q&A → explicit `APPROVE` → locked `roadmap.toml` |
| | `/run [N]` | Execute approved milestone(s) with scope verification, checks, QA gate & Lead review |
| **Inspect** | `/memory [search\|clear]` | Inspect or BM25-search persistent per-repo memory (`~800 tok/prompt` cap) |
| | `/doctor [live]` | Check CLI readiness, multi-stack detection, locks, skills, ledger & live quota |
| | `/limit [live]` | Live `agy usage` quota card (Weekly + 5-Hour pools) & Codex session telemetry |
| | `/diff [ref]` · `/undo [ref]` · `/report` | Inspect diffs, preview/run safe backup-branch rollback, export `QTR-REPORT.md` |
| | `/reset [yes]` · `/status` · `/roadmap` | Forget saved repo memory (keeps code/git/prefs), view checkpoints & roadmaps |
| | `/update` | Check latest GitHub Release, notes summary & safe update commands (`QTR_NO_UPDATE_CHECK=1` opts out) |

---

## Built-in Skill Packs

6 validated YAML-frontmatter Markdown skill packs embedded in `qtr` (max `12 KB` each, strictly advisory — never weakens sandbox, `allowed_paths`, or checks):

| Skill Pack | Purpose |
| :--- | :--- |
| `multi-round-debate` | Bounded 1–5 round architecture & QA cross-examination |
| `security-audit` | Auth/RBAC, tenant isolation, input/secrets & negative QA |
| `tdd-feature` | Red-green-refactor implementation inside `allowed_paths` |
| `bug-hunt` | Root-cause analysis, reproduction hypothesis & minimal fix |
| `ui-ux-polish` | Theme consistency, accessibility, interaction states & responsiveness |
| `release-readiness` | Exact SHA tracking, probes, rollback drills & external gate separation |

Override, import from `~/.agents/skills` & `~/.gemini/config/skills` (`/skill import`), install from local path / `https://` / `skills.sh` (`/skill search --online <q>` → `/skill install <owner/repo/skill>`), or add custom skills in `$XDG_CONFIG_HOME/qtr/skills/*.md` (`user`) or `<repo>/.qtr/skills/*.md` (`repo`, highest precedence). In `auto` mode, Lead sees only compact 1-line enabled descriptions and routes 0–1 skill per sub-agent (never resending full bodies on `--conversation` follow-up rounds).

---

## Headless Subcommands & CI Automation

```bash
# Health & multi-stack readiness check (Rust / Node / Flutter cwd / Python)
qtr doctor --engine agy-solo

# Generate starter roadmap.toml with auto-detected checks
qtr init --engine agy-solo --out roadmap.toml

# Interactive read-only planning
qtr plan --engine agy-solo --skill security-audit --execute

# Run approved milestones with custom Dual pair, QA gate, parallel checks & local commits
qtr run --config roadmap.toml --engine dual --lead-provider claude --dev-provider agy \
  --qa-gate --parallel-checks --fail-fast --commit-accepted --show-quota --execute

# Export Markdown report, inspect diff, or safely rollback (creates qtr-backup/<epoch>)
qtr report --out QTR-REPORT.md
qtr diff --ref HEAD~1
qtr rollback --ref HEAD~1 --execute

# Phase 1–3 power & governance commands (dry-run by default where mutating)
qtr doctor --fix                                     # reclaim confirmed-stale locks & repair corrupt prefs
qtr completions bash                                 # bash | zsh | fish | powershell
qtr policy init && qtr policy check                  # enforce qtr.policy.toml (paths, diff cap, commands, models)
qtr audit verify && qtr audit tail                   # verify SHA-256 hash-chained audit.jsonl integrity
qtr worktree create M01_auth                         # dry-run; add --execute for isolated .qtr-worktrees/M01_auth
qtr pr                                               # dry-run Markdown preview; add --execute to run gh pr create

# Explicit resume from a saved checkpoint (never auto-resumes after exit/timeout/Ctrl+C)
qtr run --resume /path/to/checkpoint-<run_id>.json --execute
```

Set `min_remaining_quota_pct = 20.0` under `[budgets]` to pause cleanly with exit code `13` (`quota_low`) when remaining quota drops below your floor.

---

## Safety Model

### Enforced by `qtr`
- **External state:** Locks (`0600`), checkpoints, `ledger.json`, `memory.json`, service logs, and `preferences.toml` live outside your repo (`~/.local/state/qtr/<repo-hash>/` with `0700` dir on Unix, or `%LOCALAPPDATA%\qtr\<repo-hash>\` on Windows).
- **Zero shell interpolation:** All external CLIs, checks, and dev servers run via `std::process::Command` argv arrays in isolated process groups/trees (Unix `setsid` + `SIGTERM` → `SIGKILL`, Windows `taskkill /T /F`) on timeout, `Ctrl+C`, or `--fail-fast`.
- **Strict schema & path validation:** `deny_unknown_fields` on configs/JSON outputs, fenced JSON stripping, `git status --porcelain=v1 -z -uall` scope verification, and `validate_allowed_path` blocking path traversal.
- **Secret redaction:** Redacts API keys, Bearer tokens, private key blocks, and sensitive key-value pairs before writing logs, checkpoints, or `memory.json`.
- **Safe rollback:** Always creates a `qtr-backup/<epoch>` branch first and never deletes untracked files.
- **Never bypasses sandboxes or pushes remotely:** Zero `--dangerously-*` / `--yolo` / `--trust` flags and zero `git push`.

### Cross-Platform Support & Current Verification Scope
- **Linux (Fedora / Ubuntu):** Full feature set verified locally (`cargo test` passing, including raw-TTY `/` palette arrow keys, `setsid` dev server groups, `0600`/`0700` state files, and Linux terminal log pop-out).
- **macOS:** Cross-platform Unix implementation including `Terminal.app` (`osascript`) live log pop-out without GNU `tail --pid`. Compiled & tested via the `macos-latest` CI matrix job.
- **Windows (native & WSL2):**
  - Native Windows `#[cfg(windows)]` layer (`LOCALAPPDATA`/`APPDATA`/`USERPROFILE` paths, `PATHEXT` shim resolution for `codex.cmd`/`claude.cmd`/`gemini.cmd`/`npm.cmd`/`flutter.bat`, `taskkill /T /F /PID` process-tree cleanup, safe PowerShell `Get-Content -Wait` hint, standard line-input fallback). `libc` is scoped strictly to `[target.'cfg(unix)'.dependencies]`.
  - Bash-script integration tests in `tests/integration.rs` are gated `#![cfg(unix)]`; cross-platform unit tests, Clippy, and release builds run on all 3 OSes in `.github/workflows/ci.yml` (`ubuntu-latest`, `macos-latest`, `windows-latest`).
  - For the full raw-TTY `/` arrow-key dropdown experience on Windows today, WSL2 is recommended.
- **Update notifications:** Interactive `qtr` checks `QT-LabX/qtr` GitHub Releases at most once every 24h in the background (strict HTTPS, zero telemetry, opt out via `QTR_NO_UPDATE_CHECK=1`, skipped in `--dry-run`/CI/non-TTY). Run `/update`, `qtr update`, or `qtr --version` anytime — binaries are never auto-overwritten.
- Real live `agy` (`1.6.1`, including `agy usage --output-format json`) and `codex-cli` (`0.179.0`) probes and sessions have been verified locally on Fedora; `claude` and `gemini` adapters are verified via contract/flag/envelope tests using mock CLIs.
- `codex-cli` does not expose a standalone `codex usage` subcommand; Codex quota percentages appear only when `codex exec --json` emits `rate_limits` events.

---

## Contributing & Security

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
- Read [SECURITY.md](SECURITY.md) for our threat model and responsible vulnerability disclosure.
- Architecture roadmap notes: [docs/ARCHITECTURE-PLAN.md](docs/ARCHITECTURE-PLAN.md).

## License

MIT © 2026 [QT LabX](https://qtlabx.com) — see [LICENSE](LICENSE).
