# `qtr` v0.3 — Next-Generation Architecture & Implementation Plan

> **Project:** `qtlabx-relay` (`qtr`) — QT LabX  
> **Document Type:** Implementation-Ready Technical Blueprint (`Q01`–`Q06`)  
> **Status:** Planned (ready to build phase-by-phase or execute directly via `qtr`)  
> **Baseline:** `qtr v0.2.0` (14 unit tests + 31 integration tests = 45/45 passing)

---

## 1. Vision & Architecture Overview

`qtr v0.3` evolves **QT LabX Relay** from a fixed `Codex + AGY` pair into a **Universal Multi-Engine AI Engineering Coordinator** with pluggable lead/developer engines, first-class reusable skills, and deterministic Rust-native tools.

### 1.1 Non-Negotiable Core DNA (Preserved from `v0.2`)

Every new capability in `v0.3` **must** preserve the existing safety boundaries:

- **Zero shell interpolation:** All child processes execute via `std::process::Command` argument arrays — never `sh -c` on model text.
- **Dry-run by default:** `--execute` (or explicit `/exec on`) is required for live CLI calls and state writes.
- **Strict Git preflight & scope enforcement:** Named branch verification, clean starting tree, atomic `0600` worktree lockfile, post-run `git status --porcelain=v1 -z -uall` `allowed_paths` enforcement (including renames & untracked files).
- **Process-group lifecycle safety:** Dedicated `process_group(0)` per child with `SIGTERM` → `SIGKILL` cleanup on timeout, `SIGINT`, or `SIGTERM`.
- **Fail-closed sandboxes:** Codex stays `--sandbox read-only`; AGY stays `--sandbox`. Bypass flags (`--dangerously-skip-permissions`, `--dangerously-bypass-approvals-and-sandbox`, `--approve-for-me`, `--trust`) are **never** emitted.
- **Local-only Git commits:** Opt-in via `--commit-accepted` / `allow_local_commit = true`, strictly after checks pass and Lead returns `ACCEPT`. Never `git push`.
- **Privacy & bounded state:** Secret redaction, UTF-8-safe tail-preserving truncation, `0700` state dirs / `0600` state files, immediate deletion of raw `-o` `.last.json` files.
- **Exact telemetry honesty:** Call counts and CLI-reported tokens are never presented as provider quota percentages or billing cost.

### 1.2 Pluggable `LeadEngine` + `DevEngine` Architecture

Instead of hardcoding `codex` for planning/review/chat and `agy` for coding, `qtr v0.3` introduces a clean trait boundary in `src/engine.rs` supporting **three first-class Engine Modes**:

| Mode | Lead Engine (Plan / Debate / Review) | Dev Engine (Implement / Fix) | When to Use |
| :--- | :--- | :--- | :--- |
| **`dual`** *(default when both CLIs present)* | `codex` (`--sandbox read-only`) | `agy` (`--mode auto --sandbox`) | Flagship cross-model verification: Codex leads & reviews, AGY implements & runs sub-agents |
| **`agy-solo`** *(zero-Codex full relay!)* | `agy` (`--mode plan --sandbox`, fresh thread, optional higher model/effort) | `agy` (`--mode auto --sandbox` or `accept-edits`, separate thread) | When `codex` is not installed, unauthenticated, or out of quota — **full planning, debate, coding & independent review using only AGY** |
| **`no-codex`** *(manual review / saved plan)* | None (consumes `--plan-file`, stops at `awaiting_review`) | `agy` (`--mode auto --sandbox`) | Air-gapped or owner-reviewed milestone runs with zero lead-model calls |

```mermaid
flowchart TD
    User["Owner Terminal (qtr shell / qtr run)"] --> Coord["Rust Coordinator (qtr)"]
    Coord --> Selector{"Engine Mode"}

    Selector -->|dual| CodexLead["Codex Lead (read-only)"]
    Selector -->|agy-solo| AgyLead["AGY Lead (mode=plan, sandbox, isolated thread)"]
    Selector -->|no-codex| SavedPlan["Saved Plan JSON (zero lead calls)"]

    CodexLead --> Queue["Owner-Approved Roadmap & Allowed Paths"]
    AgyLead --> Queue
    SavedPlan --> Queue

    Queue --> AgyDev["AGY Developer (mode=auto/accept-edits, sandbox, dev thread)"]
    AgyDev --> Checks["Rust Fail-Fast Verifier (parallel read-only + sequential suites)"]
    Checks -->|FAIL + budget left| AgyDev
    Checks -->|ALL PASS| QaGate{"Optional QA Gate Sub-Agent"}
    QaGate -->|enabled| FreshQa["Fresh AGY QA (mode=plan, sandbox, read-only diff review)"]
    FreshQa --> LeadReview["Lead Review (with ledger.json anti-creep rules)"]
    QaGate -->|disabled| LeadReview

    LeadReview -->|REVISE + budget left| AgyDev
    LeadReview -->|ACCEPT| Commit["Optional Local Commit + ledger.json Update"]
    LeadReview -->|BLOCKED / exhausted| Checkpoint["Atomic Checkpoint + Clean Stop"]
```

---

## 2. User-Friendly Engine Mode Selector & `agy-solo` Isolation

### 2.1 Smart Startup Detection & First-Run Picker (`src/shell.rs`)

When the user launches bare `qtr` inside any Git repo:

1. Probe `codex --version` and `agy --version` (zero API/model calls).
2. Load persisted repo preference from `~/.local/state/qtr/<repo-hash>/preferences.toml` if present (unless overridden by `--engine`).
3. If `codex` is **missing** (or on first launch with no saved preference), render a clean 1-keypress OLED selector card instead of failing with an error:

```text
╭─ QTR ENGINE SETUP ───────────────────────────────────────────────────────────────╮
│ Detected CLIs:  codex: NOT FOUND   ·   agy: 1.6.1 (OK)                           │
│                                                                                  │
│ Choose how qtr should coordinate this repository:                                │
│                                                                                  │
│   [1] Dual Relay       Codex Lead (read-only) + AGY Developer (sandbox)          │
│                        (disabled: `codex` CLI not detected in PATH)              │
│   [2] AGY Solo Relay   AGY Lead (plan/read-only) + AGY Developer (sandbox)       │
│                        Full planning, multi-round debate & independent review    │
│                        using only AGY (separate isolated conversations)          │
│   [3] Saved-Plan Only  AGY Developer only; consumes plan JSON, pauses at review  │
│                                                                                  │
│ Select [1-3] (default 2, saved to repo preferences — change anytime via /engine):│
╰──────────────────────────────────────────────────────────────────────────────────╯
```

- Pressing `Enter` accepts the smart default (`1` if both CLIs exist, `2` if only `agy` exists).
- If neither CLI is found, `qtr` exits cleanly with actionable install hints (never hangs or crashes).
- The selected mode can be switched anytime during an interactive session without restarting.

### 2.2 Interactive Slash Commands (`src/shell.rs`)

| Command | Behavior |
| :--- | :--- |
| `/engine` | Displays active engine topology (`mode`, lead binary/model/effort, dev binary/model/effort) and opens the interactive `[1-3]` picker |
| `/engine dual` | Switches to Codex Lead + AGY Dev (warns cleanly if `codex` is missing) |
| `/engine agy` or `/engine agy-solo` | Switches to AGY Lead (`--mode plan --sandbox`) + AGY Dev (`--mode auto --sandbox`) |
| `/engine manual` or `/engine no-codex` | Switches to saved-plan / pause-at-review mode |
| `/lead-model <model> [effort]` | Changes the active Lead model/effort (e.g., `/lead-model gemini-neon high` in `agy-solo` mode) |
| `/dev-model <model> [effort]` | Changes the active Developer model/effort (e.g., `/dev-model gemini-helium medium`) |

### 2.3 CLI Flags (`src/cli.rs`)

```text
--engine <dual|agy-solo|no-codex>   Select coordinator engine mode (overrides config & saved preference)
--lead-model <MODEL>                Override Lead model (Codex in dual, AGY Lead in agy-solo)
--lead-effort <EFFORT>              Override Lead effort (none|low|medium|high|xhigh|max)
--dev-model <MODEL>                 Override Developer AGY model
--skill <NAME>                      Attach a validated skill prompt pack to plan/discuss/run
--parallel-checks                   Run independent read-only checks concurrently
--qa-gate                           Enable fresh read-only AGY QA diff review before Lead review
--fail-fast                         Stop remaining checks on first failure during inner test loop
```

### 2.4 Exact Config Schema (`src/config.rs`)

Backward-compatible with all existing `v0.2` TOML files (`[engine]` and `[agy_lead]` default safely when omitted):

```toml
[engine]
mode = "agy-solo" # "dual" | "agy-solo" | "no-codex"
lead_provider = "agy" # "codex" | "agy" (validated against mode)
dev_provider = "agy" # "agy"
save_preference = true # persist choice in <state_dir>/preferences.toml

[agy_lead]
bin = "agy"
model = "gemini-helium" # e.g. higher-reasoning model when available
effort = "high" # Lead defaults to higher reasoning effort than Dev
mode = "plan" # ENFORCED: config validation rejects anything != "plan"
sandbox = true # ENFORCED: config validation rejects false
disable_slash_commands = true
no_server = false
add_worktree_dir = true
settings_file = "/path/to/reviewed-readonly-agy-settings.json" # optional

[agy]
bin = "agy"
model = "gemini-helium"
effort = "medium"
high_effort = "high"
mode = "auto" # "accept-edits" | "auto" | "plan"
sandbox = true # ENFORCED
settings_file = "/path/to/reviewed-agy-settings.json" # optional

[budgets]
max_milestones_per_run = 1
max_codex_plans = 1
max_codex_reviews_per_milestone = 3
max_agy_corrections = 4
max_model_calls = 32
wall_clock_timeout_secs = 1800
command_timeout_secs = 480
min_remaining_quota_pct = 10 # optional quota watchdog threshold (None = disabled)
```

> **Backward compatibility:** Existing `roadmap.toml` files without `[engine]` or `[agy_lead]` default to `mode = "dual"` (`lead_provider = "codex"`, `dev_provider = "agy"`). Existing `--no-codex` maps directly to `mode = "no-codex"`.

### 2.5 Strict Role Isolation in `agy-solo` Mode (Critical Security Design)

Using the same CLI family for both Developer and Reviewer introduces a risk of **self-confirmation bias** and **accidental write escalation**. `qtr` enforces four hard invariants:

1. **Read-only Lead lock:** `Config::validate()` rejects any `agy_lead.mode != "plan"` or `agy_lead.sandbox != true`.
2. **Disjoint conversation IDs:** `ledger.json` stores `agy_lead_conversation_id` and `agy_dev_conversation_id` separately. `LeadEngine` **never** passes `agy_dev_conversation_id` to `--conversation`, and `DevEngine` **never** passes `agy_lead_conversation_id`.
3. **Fresh review context:** Every Lead `REVIEW` starts from a bounded evidence packet (`changed_paths`, `diff_stat`, check exit codes & sanitized snippets, `ledger.json` prior `REVISE` requests) — never the Developer's persuasive chain-of-thought.
4. **Optional separate read-only settings file:** `agy_lead.settings_file` can allow `read_file(*)` only, while `agy.settings_file` allows scoped edits. If `agy_lead` emits any unexpected write/Bash attempt (`denied_actions`), `qtr` routes it to `PermissionDenied` cleanly instead of weakening `--sandbox`.

### 2.6 `LeadEngine` Trait (`src/engine.rs`)

```rust
pub enum LeadBackend {
    Codex,
    AgyPlan,
}

pub struct LeadRequest<'a> {
    pub role_label: &'a str,           // "PLAN", "REVIEW", "CHAT", "DEBATE", "PERM_REVIEW"
    pub prompt: &'a str,
    pub schema_path: &'a Path,
    pub worktree: &'a Path,
    pub last_msg_path: Option<&'a Path>,
    pub conversation_id: Option<&'a str>, // Only used by AgyPlan when resuming Lead thread
    pub complex_review: bool,
    pub timeout: Duration,
}

pub struct LeadResponse {
    pub json_payload: String,
    pub conversation_id: Option<String>,
    pub tokens: ExtractedTokens,
    pub quota_snapshot: Option<QuotaInfo>,
    pub denied_actions: Vec<String>,
}
```

- For **`LeadBackend::Codex`**: invokes `codex exec --sandbox read-only --json --output-schema ... --output-last-message ... --ephemeral -`, parses JSONL tokens + `rate_limits`, deletes raw `-o` file immediately.
- For **`LeadBackend::AgyPlan`**: invokes `agy --print <prompt> --output-format json --json-schema ... --mode plan --sandbox --effort <lead_effort> ...`, parses `agy 1.6.1` envelope (`structured_output` / `response` / `result`, `conversation_id`, `usage`, `denied_actions`). Note: if `agy --print` returns structured JSON wrapped inside prose or markdown fences in `response`, `src/schemas.rs` extracts and strictly validates the JSON object against the target schema (no loose guessing).
- Both backends share identical budget tracking (`max_model_calls`, `max_reported_tokens`), telemetry display (split `LEAD` vs `DEV` cards), and secret redaction.

---

## 3. First-Class Skill Pack System (`src/skills.rs` + `skills/`)

Skills are **pure, reviewed, read-only Markdown instruction packs** injected into prompts to give `qtr` specialized engineering rigor without executing arbitrary scripts.

### 3.1 Discovery Order & Safety Validation

1. **Built-in skills** (embedded at compile time via `include_str!` or shipped in `skills/*.md`): always available even when running `qtr` from any external repo.
2. **User skills** (`~/.config/qtr/skills/*.md`): personal reusable engineering standards.
3. **Repo skills** (`<worktree>/.qtr/skills/*.md`): project-specific domain/architecture rules.

**Safety invariants:**
- Strictly validated YAML-like frontmatter (`id`, `description`, `default_phase`, `recommended_subagents`, `max_bytes`).
- Hard size cap (e.g., `12 KiB` per skill) and UTF-8 boundary check so a huge skill cannot blow context budgets.
- **No executable hooks, no embedded shell commands, no `allowed_paths` widening:** Skills can only guide reasoning, structure, and checklist rigor; Rust still enforces scope, checks, and budgets.

### 3.2 Skill File Format

```markdown
---
id: security-audit
description: OWASP, authz/RLS, tenant isolation, secrets, and rule audit with parallel specialists
default_phase: discuss
recommended_subagents: 3
---

# Security Audit Skill

## Roles
1. Auth & Tenant Isolation Reviewer (RLS, session revocation, cross-tenant IDs)
2. Input, Injection & Secrets Reviewer (validation, SSRF, XSS, token/log redaction)
3. Verification & Negative-Test Reviewer (fail-closed proofs, missing tests, live gaps)

## Output Rules
- Separate verified source facts from unverified runtime/cloud assumptions.
- Never claim DB, IAM, or deployed rule behavior without direct evidence.
- Every finding must include exact file path, exploit scenario, severity (P0-P2), and minimal fix.
```

### 3.3 Core Built-In Skill Packs

| Skill ID | Purpose | Recommended Sub-Agents | Works With |
| :--- | :--- | :---: | :--- |
| `multi-round-debate` | Existing 1–5 round architecture & QA debate (upgraded for both `Codex Lead` & `AGY Lead`) | 2–4 | `/discuss`, `/skill` |
| `security-audit` | OWASP, authz/RLS, tenant isolation, secret leakage, dependency & rules audit | 3 | `/discuss`, `/run` |
| `tdd-feature` | Strict Red → Green → Refactor workflow requiring failing regression tests first | 2 | `/run`, `/plan` |
| `bug-hunt` | Root-cause reproduction, minimal blast-radius patch, and targeted regression test | 2 | `/run`, `/discuss` |
| `ui-ux-polish` | Design-system parity, responsive layout, WCAG accessibility, loading/error states | 2 | `/run`, `/discuss` |
| `release-readiness` | Migrations, Dockerfile/entrypoints, health probes, DR/rollback, external approval matrix (proven in `M06`–`M08`!) | 2 | `/run`, `/discuss` |

### 3.4 Interactive Skill UX

- `/skills` — Lists built-in, user, and repo skills with source tag (`[builtin]`, `[user]`, `[repo]`) and short description.
- `/skill <name>` — Attaches a skill to the active session (shows pill in prompt bar, e.g., `qtr[agy-solo · security-audit] ▸`).
- `/skill <name> <goal>` — Immediately launches a structured discussion or plan using that skill.
- `/skill off` — Detaches the active skill.

---

## 4. High-Power Coordinator Native Tools (Deterministic Rust)

All built-in tools execute deterministically in Rust (zero model-generated shell evaluation) and work identically in both `dual` and `agy-solo` modes.

### 4.1 `qtr doctor` / `/doctor` (`src/doctor.rs`)

One-command environment and repository readiness diagnostic (zero model calls):

- Checks `codex --version` and `agy --version` (plus active engine compatibility).
- Probes `agy usage --output-format json` (with `--execute` / `/doctor live`).
- Validates Git repo root, branch, `HEAD`, clean tree, and checks for stale `worktree-*.lock` files.
- Detects local toolchains (`node`, `npm`, `cargo`, `rustc`, `flutter`, `python3`, `git`) and prints versions.
- Validates `agy.settings_file` / `agy_lead.settings_file` JSON syntax and warns if unsafe patterns appear.
- Verifies `ledger.json` and latest checkpoint integrity.

### 4.2 Smart Project Stack Auto-Detector (`src/detect.rs`)

Eliminates manual TOML typos and wrong-directory test failures (like `flutter test` running from repo root instead of `apps/mobile`):

- Scans repository manifests during `qtr init` and `qtr plan`:
  - `Cargo.toml` (workspace or crate) → `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
  - `package.json` (`workspaces` + scripts) → `npm test --workspace <name>`, `npx --no-install tsc --noEmit -p <tsconfig>`
  - `pubspec.yaml` (root or subdirs like `apps/mobile`) → `flutter test --no-pub` with **`cwd = "apps/mobile"`** (plus warns if `.dart_tool/` is missing!)
  - `pyproject.toml` / `pytest.ini` → `pytest` (with exact `cwd`)
  - Always appends `git diff --check` as the fastest sanity check (`priority = 0`).
- Also warns before `qtr run --execute` if `node_modules/` or `.dart_tool/` is absent for configured npm/Flutter checks.

### 4.3 Git Checkpoint Diff Inspector & Safe Rollback (`src/git.rs`)

- **`qtr diff` / `/diff`:** Displays colorized `git diff --stat` and per-milestone commit summaries since run start (or against any checkpoint's `starting_head`).
- **`qtr rollback` / `/undo`:**
  - Dry-run by default: lists exact commits/files that would be affected.
  - Never runs destructive `git reset --hard` over untracked user files without explicit confirmation.
  - Creates a safety branch ref (`qtr-backup/<timestamp>`) before reverting an accepted local commit via `git revert` or restoring checkpointed edits cleanly.

### 4.4 Parallel Read-Only Verification Runner (`src/workflow.rs`)

Extends `CheckCommand` with an optional `read_only = true` / `parallel_group` flag:

- Groups fast read-only checks (e.g., `Backend types`, `Frontend types`, `Diff whitespace`, `cargo clippy`) to run concurrently in separate bounded process groups using `std::thread::scope`.
- Enforces **fail-fast cancellation**: if any check exits non-zero while `can_fix_more == true`, signals sibling checks in the group to stop cleanly (`SIGTERM` → `SIGKILL`) and feeds the exact sanitized failure snippet straight into `AGY --conversation <dev_id>`.
- Sequential heavy suites run only after fast parallel checks pass.

### 4.5 Optional Independent QA Gate Sub-Agent (`qa_gate = true`)

Before sending a milestone's passing changes to the Lead `REVIEW`:

1. Spawns one fresh, isolated, read-only AGY QA sub-agent (`--mode plan --sandbox`, separate conversation ID).
2. Sends ONLY the bounded `git diff --stat` + key diff hunks + check matrix (secret-redacted & byte-capped).
3. Asks for a concise structured report: **race conditions, missing negative tests, edge cases, scope drift, or doc-vs-code mismatches**.
4. Attaches the QA report to the Lead Review prompt — dramatically catching deep concurrency bugs (like the `M05` & `M08` Postgres races) on Round 1 instead of Round 3!

### 4.6 Structured Release & PR Packet Exporter (`qtr report` / `/report`, `src/report.rs`)

Reads `ledger.json`, latest checkpoints, and Git commit log to generate a clean, shareable Markdown summary (`QTR-REPORT.md` or stdout):

- Completed milestones table (`ID`, `Commit SHA`, `Engine Mode`, `Lead Reviews`, `Dev Fixes`, `Checks Passed`).
- Split Lead vs Dev telemetry summary (calls & CLI-reported tokens, with honest disclaimer).
- Security/scope guarantees enforced (zero out-of-scope edits, zero remote pushes).
- Open external/manual gates carried forward from milestone summaries.

### 4.7 Live Quota & Cost-Guard Watchdog (`src/limits.rs`, `src/workflow.rs`)

- Before starting each milestone in a multi-milestone run, queries `agy usage --output-format json` (when `--show-quota` or `min_remaining_quota_pct` is configured).
- If `remaining_percent < min_remaining_quota_pct`, checkpoints cleanly with a new `StopKind::QuotaLow` reason and **pauses before burning tokens mid-milestone**.
- Also supports graceful warning banners at `< 25%` remaining.

---

## 5. Exact Rust Module Layout (`v0.3`)

```text
src/
├── main.rs        # Subcommand dispatch (+ doctor, report, diff, rollback)
├── cli.rs         # Flags (--engine, --lead-model, --dev-model, --skill, --qa-gate, --parallel-checks)
├── config.rs      # [engine], [agy_lead], preferences.toml, CheckCommand.cwd/parallel_group, quota guard
├── engine.rs      # NEW: LeadEngine trait, LeadBackend (Codex | AgyPlan), isolated conversation tracking
├── detect.rs      # NEW: Stack auto-detector (Cargo, npm workspaces, Flutter cwd, Python)
├── skills.rs      # NEW: Built-in + user + repo skill registry & safe frontmatter validator
├── doctor.rs      # NEW: `qtr doctor` environment, lock, settings & toolchain health check
├── report.rs      # NEW: `qtr report` Markdown PR/release packet exporter
├── error.rs       # Add StopKind::QuotaLow (exit code 13)
├── git.rs         # Add diff_since() + safe backup-ref rollback helpers
├── state.rs       # Extend MilestoneLedger with agy_lead_conversation_id, engine_mode, qa_notes
├── schemas.rs     # Add QaGateReport schema + strict JSON fence extraction for AgyPlan lead output
├── limits.rs      # Quota threshold evaluator for watchdog
├── process.rs     # Reusable process-group runner supporting parallel group cancellation
├── chat.rs        # Route chat/debate/permission-review through LeadEngine (works in agy-solo!)
├── plan.rs        # Route interactive planning through LeadEngine + detect.rs suggestions
├── workflow.rs    # Use LeadEngine, optional QA gate, parallel checks, skill injection, quota guard
├── shell.rs       # Startup engine setup wizard, /engine, /lead-model, /dev-model, /skills, /skill, /doctor, /diff, /report
└── ui.rs          # Engine mode badge, split LEAD/DEV cards (CODEX or AGY-PLAN), skill pill, selector card
skills/
├── multi-round-debate.md
├── security-audit.md      # NEW
├── tdd-feature.md         # NEW
├── bug-hunt.md            # NEW
├── ui-ux-polish.md        # NEW
└── release-readiness.md   # NEW
```

---

## 6. Phased Implementation Roadmap (`Q01`–`Q06`)

Every milestone is self-contained, testable with fake `codex` and `agy` executables (zero API cost), and leaves `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` green.

### `Q01-engine-abstraction` — Pluggable `LeadEngine` Trait & Dual-Mode Refactor
- **Files:** `src/engine.rs` (new), `src/config.rs`, `src/cli.rs`, `src/state.rs`, `src/schemas.rs`, `src/workflow.rs`, `src/chat.rs`, `src/plan.rs`
- **Deliverables:**
  - Add `[engine]` and `[agy_lead]` config structs with strict enforcement (`agy_lead.mode == "plan"`, `agy_lead.sandbox == true`).
  - Extract `LeadEngine` trait wrapping existing `codex exec` behavior (`LeadBackend::Codex`) and adding `LeadBackend::AgyPlan`.
  - Split `ledger.json` conversation tracking into `agy_lead_conversation_id` and `agy_dev_conversation_id` (zero cross-sharing).
  - Add `--engine <dual|agy-solo|no-codex>`, `--lead-model`, `--lead-effort`, `--dev-model`.
- **Verification:** Existing 45/45 tests stay green + new unit tests verifying `agy_lead` rejects non-`plan` mode and `sandbox = false`, and `AgyPlan` never receives Dev's `conversation_id`.

### `Q02-agy-solo-mode-and-selector` — Full AGY-Only Relay & User-Friendly Setup UX
- **Files:** `src/shell.rs`, `src/ui.rs`, `src/engine.rs`, `src/chat.rs`, `src/plan.rs`, `src/workflow.rs`, `tests/integration.rs`
- **Deliverables:**
  - Startup smart CLI probe + 1-keypress OLED Engine Setup Selector card (auto-defaults to `agy-solo` when `codex` is missing).
  - Persist repo preference in `<state_dir>/preferences.toml`.
  - Add `/engine`, `/engine dual|agy|manual`, `/lead-model`, `/dev-model` slash commands.
  - Update OLED cards/handoffs/banners to render `AGY-LEAD` (`plan/read-only`) vs `AGY-DEV` (`sandbox`) cleanly when running in `agy-solo`.
  - Verify full **plan → implement → inner check-fix → multi-round debate → independent review → ACCEPT → local commit** flow with **fake `agy` only (no `codex` binary in PATH!)**.
- **Verification:** Integration test `agy_solo_full_round_trip_without_codex_binary` + `engine_selector_persists_preference_and_isolates_conversations`.

### `Q03-doctor-and-stack-detector` — `qtr doctor` & Smart Stack Auto-Detection
- **Files:** `src/detect.rs` (new), `src/doctor.rs` (new), `src/main.rs`, `src/plan.rs`, `src/shell.rs`, `tests/integration.rs`
- **Deliverables:**
  - Implement `detect_project_stack(worktree)` for Rust, Node/npm workspaces, Flutter (exact `cwd` + `.dart_tool/` check), and Python.
  - Wire auto-detected `CheckCommand` suggestions into `qtr init` and `qtr plan`.
  - Implement `qtr doctor` / `/doctor` with structured pass/warn/fail table (zero model calls).
- **Verification:** Integration tests on temp multi-app repo (root `package.json` + `apps/mobile/pubspec.yaml` + `Cargo.toml`) confirming exact `cwd` detection and `doctor` output.

### `Q04-skill-registry` — Built-In, User & Repo Skill Packs
- **Files:** `src/skills.rs` (new), `skills/*.md` (5 new built-in skills), `src/cli.rs`, `src/shell.rs`, `src/chat.rs`, `src/workflow.rs`, `tests/integration.rs`
- **Deliverables:**
  - Compile-time embedded built-in skills (`multi-round-debate`, `security-audit`, `tdd-feature`, `bug-hunt`, `ui-ux-polish`, `release-readiness`).
  - Safe loader for `~/.config/qtr/skills/*.md` and `<worktree>/.qtr/skills/*.md` with frontmatter & byte-cap validation.
  - Add `/skills`, `/skill <name> [goal]`, `/skill off`, and `--skill <name>`.
- **Verification:** Unit tests for frontmatter validation, oversized-skill rejection, override precedence (`repo > user > builtin`), and integration test confirming skill instructions appear in Lead/Dev prompts without modifying `allowed_paths`.

### `Q05-qa-gate-and-parallel-checks` — Independent QA Gate & Parallel Read-Only Verifier
- **Files:** `src/workflow.rs`, `src/process.rs`, `src/schemas.rs`, `src/config.rs`, `src/cli.rs`, `tests/integration.rs`
- **Deliverables:**
  - Optional `qa_gate = true` (`--qa-gate`): fresh isolated read-only AGY QA sub-agent reviews git diff before Lead `REVIEW` and attaches findings to review packet.
  - Optional `parallel_group` on `CheckCommand` (`--parallel-checks`): runs independent read-only checks concurrently with fail-fast cancellation across sibling process groups.
- **Verification:** Integration tests confirming parallel checks finish faster than sequential sum, fail-fast stops sibling checks cleanly, and `qa_gate` uses a separate read-only session ID.

### `Q06-report-diff-and-quota-guard` — Reports, Safe Rollback & Quota Watchdog
- **Files:** `src/report.rs` (new), `src/git.rs`, `src/limits.rs`, `src/error.rs`, `src/main.rs`, `src/shell.rs`, `src/workflow.rs`, `README.md`, `tests/integration.rs`
- **Deliverables:**
  - Add `qtr report` / `/report` exporting `QTR-REPORT.md` from `ledger.json` + checkpoints + git log.
  - Add `qtr diff` / `/diff` and dry-run-first `qtr rollback` / `/undo` with automatic backup branch ref.
  - Add `min_remaining_quota_pct` pre-milestone watchdog (`StopKind::QuotaLow`, exit code `13`).
  - Update `README.md` and `examples/demo.sh` to showcase both `dual` and `agy-solo` modes.
- **Verification:** Integration tests for `report` output accuracy, `rollback` preserving untracked user files, and `QuotaLow` clean pause before starting a milestone.

---

## 7. Verification Matrix (Must Pass After Every Milestone)

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Every new feature must include deterministic **fake-CLI tests** (`PATH` containing only fake binaries for `agy-solo` tests — proving zero hidden dependency on `codex`!).

---

## 8. Explicit Non-Goals (Keeping `qtr` Fast, Small & Trustworthy)

- No web UI server, background daemon, or database requirement — stays a single fast Rust binary on Linux/Fedora.
- No automatic `git push`, PR creation, cloud deployment, or secret management.
- No disabling `--sandbox` or passing `--dangerously-*` flags in any engine mode.
- No executing shell snippets parsed from model output or skill Markdown files.
- No claiming local call/token telemetry represents provider quota percentages or billing cost.
