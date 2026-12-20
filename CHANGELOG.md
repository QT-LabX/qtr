# Changelog

All notable changes to `qtr` (`qtlabx-relay`) are documented in this file.

## [0.13.0] — 2026-12-20

### Added / Fixed
- **`/stats` dashboard (`src/memory.rs`, `src/shell/memory_ui.rs`, `src/shell/mod.rs`):** Shows local memory breakdown (chat/audit/verify, approx stored tokens, disk bytes, unique speakers), saved history count, audit chain status, and actor counts.
- **`/export [file.md]` (`src/shell/memory_ui.rs`, `src/shell/mod.rs`):** Exports persistent repo memory to a secret-redacted Markdown file under `<state_dir>/exports/`.
- **Custom agent profiles `.qtr/agents.toml` (`src/agents.rs`, `src/chat.rs`):** Loads validated reusable specialist personas and injects them into the Lead catalog.
- **`depends_on` wave DAG (`src/schemas.rs`, `src/chat.rs`):** Orders sub-agent briefs into sequential topological waves (parallel inside each wave, cycle-safe fallback) so writers finish before dependent verifiers start. Also fixed `CODEX_CHAT_SCHEMA` `rounds` maximum (`5` → `12`).
- **Port-conflict auto-detection (`src/services.rs`):** Fails fast when `expected_port` is already occupied externally and suggests the next free loopback TCP port (`find_next_free_port`).
- **`qtr pkg` host package helper (`src/pkg.rs`, `src/cli.rs`, `src/main.rs`):** Safe argv-only allowlist (`npm`, `pnpm`, `yarn`, `cargo`, `pip`, `pip3`, `flutter`, `dart`), dry-run by default, explicit confirmation on `--execute`, logged to `audit.jsonl`.
- **Live sub-agent `[retry]` indicator (`src/chat.rs`):** Marks auto-retried sub-agents with `[retry]` in the live parallel pool tree row.
- **PR review comment formatter (`src/github_pr.rs`):** Added `qtr pr comment` outputting CI-ready secret-redacted Markdown for piping into `gh pr comment --body-file -`.

## [0.12.3] — 2026-12-20

### Added / Fixed
- **Crash-safe input history (`src/shell/mod.rs`):** Saves `history.json` immediately after each entered command/prompt (in addition to `/exit` and EOF), matching `memory.json`'s immediate per-turn persistence (`record_and_save`) so mid-chat disconnects or `Ctrl+C` never lose session history.
- **Bounded automatic sub-agent retry (`src/chat.rs`):** `run_parallel_agy_tasks` now automatically retries once on transient sub-agent crashes/EOF/timeouts (resuming `conversation_id` when returned), while strictly skipping permission denials, invalid model/flag errors, and auth failures.

## [0.12.2] — 2026-12-20

### Fixed
- **Codex non-Git / greenfield compatibility (`src/workflow.rs`):** `build_codex_args` now passes `--skip-git-repo-check` when running outside a Git repository (via `detect_repo_root(worktree).is_err()`), so `dual` mode (Codex + AGY) works cleanly in empty/greenfield folders instead of crashing.
- **Removed conflicting AGY hard wall-clock `--print-timeout` (`src/engine.rs`, `src/chat.rs`, `src/workflow.rs`):** Passes `--print-timeout 0s` so AGY does not prematurely kill active long-running builds/tests/audits; QTR's activity-based idle watchdog (`src/process.rs`) terminates only genuinely stuck/unresponsive runs.

## [0.12.1] — 2026-12-20

### Fixed / Improved
- **Sub-agent prompt truncation cap raised (`src/chat.rs`):** Added `SUBAGENT_TASK_MAX_BYTES = 6000` (was hardcoded `1800`) for initial briefs, follow-up messages (both resumed and fallback), and permission-retry revised tasks so multi-step instructions no longer get cut off mid-task.
- **Writer-then-verifier sequencing rules (`src/chat.rs`):** Added explicit `SEQUENCING RULE` instructions in both initial chat (`discuss_with_agy`) and follow-up debate prompts so Lead does not run a verifier/QA agent in parallel against a file still being created or edited by a writer agent in the same round.

## [0.12.0] — 2026-12-20

### Added / Improved
- **Greenfield / Non-Git Workspace Launch (`src/plan.rs`, `src/shell/mod.rs`, `src/git.rs`):** Interactive `qtr` now opens cleanly from ANY folder (even an empty non-Git directory like `~/Documents/test`) via `resolve_workspace_or_git`, showing `Workspace (greenfield · no git yet)` and clean `/git` status — no `git init` required to start planning, scaffolding, building, and testing!
- **AI-Controlled Dynamic Rounds up to 12 (`src/chat.rs`, `src/prompt.rs`):** Raised `MAX_DEBATE_ROUNDS` from `5` → `12` so Lead dynamically chooses how many build/QA/audit rounds (1–12) a task needs, stopping early as soon as `done: true`, alongside automatic per-sub-agent skill routing.

## [0.11.0] — 2026-12-20

### Added / Fixed
- **Multi-variant & scalable service discovery (`src/services.rs`):**
  - Auto-discovers ALL runnable `dev:*`, `serve:*`, and non-prod `start:*` scripts per `package.json` as `<folder>:<script>` (e.g. `enterprise-api:dev:synthetic`, `enterprise-web:dev:synthetic`) so Lead and `/dev start` can launch synthetic/demo/custom backend + frontend stacks simultaneously.
  - Scans `services/*` in addition to root and `apps/*`, infers `PORT=NNNN` from script definitions, and supports optional `.qtr/services.toml` custom argv-only service manifests (with strict `cwd` path-escape validation) for arbitrarily large multi-service repos.

## [0.10.1] — 2026-12-20

### Fixed / Improved
- **Multi-service `/dev start` & `/dev stop` (`src/shell/mod.rs`):** `/dev start` now accepts multiple service names (`/dev start backend frontend`, `/dev start backend,frontend yes`), `all` (`/dev start all`), and multi-pick (`1,2` / `all`) in the interactive menu — instead of silently ignoring every service after the first. `/dev stop` supports multiple names symmetrically.

## [0.10.0] — 2026-12-20

### Added
- **Image attachment support (`/image`, `src/images.rs`, `src/engine.rs`, `src/chat.rs`, `src/shell/mod.rs`, `src/prompt.rs`):**
  - `/image <path>` (drag-and-drop quoted paths supported), `/image list`, `/image clear`, and live `[N img]` prompt badge.
  - Validates file existence, allowed extensions (`png`, `jpg`, `jpeg`, `webp`, `gif`), size cap (`<= 10 MiB`), and magic-byte signatures; stages private copies outside the target repo under `<state_dir>/attachments/` (`0600` on Unix) and auto-cleans after sending or exiting.
  - Native **Codex** `--image <FILE>` attachment AND live-verified **AGY** `read_file` vision via `--add-dir <attachments_dir>`.

## [0.9.5] — 2026-12-20

### Improved
- **Activity-based idle timeout (`src/process.rs`, `src/chat.rs`):** Child processes are no longer killed by a hard wall-clock timer while actively producing output — `last_activity_ms` resets on every stdout/stderr chunk and only terminates when truly unresponsive for `timeout` seconds. Raised default sub-agent idle timeout (`240s` → `600s`) to accommodate heavy buffered `agy --output-format json` audit/fix tasks.

## [0.9.4] — 2026-12-20

### Fixed
- **AGY-LEAD planner receiving Codex model in `dual` mode (`src/shell/mod.rs`, `src/plan.rs`):** `session_args` now checks `(engine_mode, lead_provider)` so `dual:agy+agy` passes `agy_lead_cfg.model`/`effort` instead of `codex_cfg.model` (`gpt-6.1-terra`), and `run_plan` ignores OpenAI model IDs when invoking `AgyPlan`.
- **Stale `qtr v0.3 · Initialized` banner (`src/plan.rs`):** Switched to `env!("CARGO_PKG_VERSION")`.

## [0.9.3] — 2026-12-20

### Added
- **Persistent input history across restarts (`src/shell/memory_ui.rs`, `src/shell/mod.rs`):** Up/Down arrow command & prompt history is now saved (secret-redacted, `0600` on Unix, capped at 100 entries) to `<state_dir>/history.json` on `/exit`, `/quit`, and EOF, and flushed alongside `memory.json`. Restored automatically on next `qtr` launch and cleared on `/reset`.

## [0.9.2] — 2026-12-20

### Added / Improved
- **Coordinator-Verified read-only Git snapshot (`src/git.rs`, `src/shell/mod.rs`, `src/chat.rs`):** QTR now runs `git status -sb`, `branch -vv`, `log -n 10`, `remote -v`, `diff --stat`, and `worktree list` directly outside the AI sandbox (redacting secrets) and auto-injects them into Lead & `/discuss` prompts — eliminating `.git` permission errors on linked Git worktrees. Added `/git` slash command & autocomplete entry.
- **Clearer `/access full` warning & guardrails (`src/shell/mod.rs`, `src/chat.rs`):** Explicitly warns that unattended local edits/commands may modify repo files (review with `/diff` or `/git`), keeps `--sandbox` ON with zero `git push`/destructive commands/secrets, and tells sub-agents not to create unrequested files during read-only audits/plans.
- **Reduced Round 2 truncation (`src/chat.rs`):** Raised `prev.reply` follow-up cap (`1200` → `3200`), `AGY_REPLY_MAX_BYTES` (`4500` → `6500`), and `CODEX_SYNTH_NOTE_MAX_BYTES` (`4200` → `6000`).

## [0.9.1] — 2026-12-20

Phase 1–3 deep audit fixes.

### Fixed
- **Audit chain fail-closed & unambiguous hashing (`src/audit.rs`):** `append_event` now fails closed on unreadable/corrupt `audit.jsonl` instead of restarting at `seq=1`, and `entry_hash` length-prefixes variable fields to prevent newline smuggling.
- **Policy-as-code full enforcement (`src/policy.rs`, `src/git.rs`, `src/workflow.rs`):**
  - `forbidden_paths` basename rules (e.g. `.env`) now block nested paths like `apps/api/.env` and `.env.*` variants.
  - Added `git::diff_line_count` (`git diff --numstat HEAD`) and enforced real `max_diff_lines` in both `workflow.rs` and `qtr policy check`.
  - Enforced `require_checks` and `forbidden_commands` before executing milestone checks, and checked active `claude`/`gemini`/`complex_review_model` against `allowed_models`.
- **Fail-over classifier precision & coverage (`src/failover.rs`, `src/workflow.rs`):** Replaced bare `"429"` substring matching with explicit HTTP/status contexts (`http 429`, `status 429`, etc.), wired Claude/Gemini/AGY exits to log `failover_eligible` to `audit.jsonl`.
- **PR safety & redaction (`src/github_pr.rs`, `src/state.rs`):** Added defense-in-depth `redact_secrets`, explicit `--head <branch>`, refused `--execute` when audit chain verification fails, and used `StateStore::load_ledger_from`.
- **Worktree hygiene (`src/worktree.rs`):** Lossless `OsStr` path passing, `.gitignore` reminder for `.qtr-worktrees/`, and cleanup of empty parent dir on failure.
- **Windows repeat `doctor --fix` (`src/doctor.rs`) & completions parity (`src/completions.rs`):** Removes pre-existing `preferences.toml.bak` before rename, added `--dry` and `--target-ref` aliases, and added a unit test verifying 100% flag parity with `cli.rs`.

## [0.9.0] — 2026-12-20

Phase 3 of `docs/AUDIT-AND-ROADMAP.md` (power features).

### Added
- **Tamper-evident hash-chained audit log (`src/audit.rs`, F-01):** Pure-Rust FIPS 180-4 SHA-256 (NIST-verified, zero new crates) chaining every secret-redacted entry in `<state_dir>/audit.jsonl` (`0600`). Added `qtr audit verify` / `qtr audit tail` and `doctor` chain checks.
- **Policy-as-code (`src/policy.rs`, F-02):** Strict `qtr.policy.toml` (`deny_unknown_fields`) enforcing `allowed_paths`, `forbidden_paths`, `forbidden_commands`, `max_diff_lines`, `allowed_models`, `allow_local_commit`, and `require_checks` inside Rust (`workflow.rs` + `doctor.rs`). Added `qtr policy init` / `qtr policy check`.
- **Provider fail-over foundation (`src/failover.rs`, F-08):** Classifies `quota_exhausted`, `rate_limited`, `auth_expired`, and `cli_unavailable` (never failing over on sandbox denials) and exposes deterministic installed-provider fallback chains; surfaced in AGY exit errors.
- **Git worktree isolation (`src/worktree.rs`, F-16):** Added `qtr worktree [list|create <id>|remove <id>] [--execute]` (dry-run by default; strict milestone slug validation; creates `qtr/<id>` branches under `.qtr-worktrees/<id>` and logs to `audit.jsonl`).
- **GitHub PR integration (`src/github_pr.rs`, F-24):** Added `qtr pr [--execute]` (dry-run Markdown preview by default from `ledger.json`, checks, and audit verification; `--execute` runs `gh pr create` via argv array).

## [0.8.0] — 2026-12-20

Phase 2 of `docs/AUDIT-AND-ROADMAP.md` (credibility & portability).

### Fixed
- **Windows `cargo test` failure (`src/detect.rs`):** Normalized detected relative paths (`strip_prefix`) to forward slashes (`/`) so multi-stack `cwd` values (e.g. `apps/mobile`) match identically on Windows, macOS, and Linux and keep generated `roadmap.toml` files portable across OSes.

### Added
- **Cross-platform integration smoke tests (`tests/cross_platform.rs`, B-04 / F-32):** Pure-Rust, bash-free tests covering `--version`, `--help`, `completions`, multi-stack `init` + `doctor`, `doctor --fix` corrupt-prefs backup, `diff`, and `rollback` dry-run on Linux, macOS, and Windows.
- **SBOM & keyless build provenance (`.github/workflows/release.yml`, F-06):** Generates CycloneDX `qtr-sbom.cdx.json` from `Cargo.lock` and attaches GitHub Sigstore/SLSA provenance attestations to all release archives + `SHA256SUMS.txt`.
- **Package-manager templates (`packaging/`, F-28):** Added Homebrew formula template (`packaging/homebrew/qtr.rb`), Scoop manifest template with `autoupdate` (`packaging/scoop/qtr.json`), and Cargo/release install guide (`packaging/README.md`).

### Changed
- **Modularized `src/shell/` (C-01, step 1):** Split `src/shell.rs` into `src/shell/mod.rs`, `src/shell/help.rs`, `src/shell/models.rs`, and `src/shell/memory_ui.rs` with zero behavior change.

## [0.7.1] — 2026-12-20

### Fixed
- **Windows CI Clippy (`src/platform.rs`):** Marked `bin_exists_on_path` `#[cfg_attr(windows, allow(dead_code))]` since it is only used by Unix terminal pop-out paths (`macos` / Linux).
- **Dependabot MSRV pin (`.github/dependabot.yml`):** Ignored `dtolnay/rust-toolchain` so Dependabot stops bumping the pinned `@1.88` MSRV toolchain ref.

## [0.7.0] — 2026-12-20

Phase 1 of `docs/AUDIT-AND-ROADMAP.md` (stabilize).

### Added
- **Stale-lock detection (B-03):** Worktree lock errors now report whether the holder PID is running or stale. Locks are still **never** auto-deleted by a run (fail-closed invariant preserved).
- **`qtr doctor --fix` (F-18):** Reclaims only locks whose recorded PID is confirmed dead (live/unknown locks are preserved) and backs up an unreadable `preferences.toml` to `.bak`. `qtr doctor` now shows per-lock liveness.
- **`qtr completions <bash|zsh|fish|powershell>` (F-17):** Prints shell completion scripts.
- **Supply-chain checks (C-06):** `.github/workflows/security.yml` (`cargo audit` + `cargo deny`, weekly), `deny.toml`, and Dependabot for Cargo + GitHub Actions.
- **MSRV (C-07):** `rust-version = "1.88"` plus an MSRV CI job.

### Changed
- **Per-provider Lead model prefs (B-02):** `preferences.toml` now stores `lead_models` per provider (`codex` / `agy`); the legacy shared `lead_model` is only used as a family-checked fallback.

## [0.6.4] — 2026-12-20

### Fixed
- **Model leak across engines (`src/shell.rs`):** A saved lead model from one provider (e.g. `gemini-helium` from AGY-Lead) was applied to Codex, showing `CODEX · gemini-helium`. Startup now applies a saved lead model only if it matches the active engine (OpenAI ids → Codex, others → AGY-Lead).
- **Non-Unix build hygiene (`src/prompt.rs`, `src/platform.rs`):** Silenced Unix-only dead-code/unused-import warnings on Windows and removed a `needless_return` risk.

### Added
- **`docs/AUDIT-AND-ROADMAP.md`:** Internal audit (findings with severities) and a 33-item futuristic feature roadmap with sequencing.

## [0.6.3] — 2026-12-20

### Added / Fixed
- **ChatGPT / OpenAI Codex model list (`src/shell.rs`):** Expanded Codex Lead model picker choices to include `gpt-6.1-terra`, `gpt-6.2-sol`, `gpt-5.4`, `gpt-5.3-codex`, `gpt-5.2-codex`, `gpt-5.1-codex`, `gpt-5-codex`, `gpt-5`, `o3`, and `o4-mini`, and stopped stale `gemini-*` values from showing at the top of the Codex list.

## [0.6.2] — 2026-12-20

### Fixed
- **Engine-aware `/limit` cards (`src/plan.rs`, `src/ui.rs`):** Dual mode shows both Lead and Dev cards labeled by actual active providers (`CODEX`, `AGY-LEAD`, `CLAUDE-LEAD`, `GEMINI-LEAD`); single-engine modes (`agy-solo`, `no-codex`) now render only the single active card via `single_limit_card`.

## [0.6.1] — 2026-12-20

### Fixed
- **Live animated spinner for `/limit` (`src/plan.rs`):** Replaced the static `⠋` print during `fetching live AGY account quota…` with the animated `StartupSpinner` (80ms frame ticks + live elapsed seconds + clean erase on finish/drop).

## [0.6.0] — 2026-12-20

### Added
- **Update Notifier, `/update`, & `qtr --version` (`src/update.rs`, `src/cli.rs`, `src/shell.rs`):**
  - 24-hour cached, non-blocking background check against `https://api.github.com/repos/QT-LabX/qtr/releases/latest` (zero telemetry, strict HTTPS via `curl`, skipped in `--dry-run`/CI/non-TTY, opt-out via `QTR_NO_UPDATE_CHECK=1`).
  - Calm one-line startup update banner when a newer semver GitHub Release is published.
  - Added `/update`, `qtr update`, and `-V` / `--version` with safe copy-paste update commands (`SHA256SUMS.txt`, `cargo install --git ... --tag`, `git pull && cargo build --release`); never auto-overwrites binaries.
- **Automated 3-OS GitHub Release Workflow (`.github/workflows/release.yml`):**
  - Pushing a `v*` tag builds native Linux (`x86_64`), macOS (`aarch64`), and Windows (`x86_64`) archives, generates `SHA256SUMS.txt`, and publishes a GitHub Release with auto-generated notes.

## [0.5.0] — 2026-12-20

### Added
- **Cross-Platform Support & 3-OS CI Matrix (`src/platform.rs`, `.github/workflows/ci.yml`):**
  - Scoped `libc` strictly to `[target.'cfg(unix)'.dependencies]`; added `#[cfg(unix)]` / `#[cfg(windows)]` / `#[cfg(target_os = "macos")]` helpers for private state files, `LOCALAPPDATA`/`APPDATA`/`USERPROFILE` directories, Windows `PATHEXT` shim resolution (`codex.cmd`, `npm.cmd`, `flutter.bat`), `taskkill /T /F /PID` tree cleanup, macOS `Terminal.app` (`osascript`) live log pop-out without GNU `tail --pid`, and non-Unix prompt fallback.
  - Upgraded `.github/workflows/ci.yml` to `ubuntu-latest`, `macos-latest`, and `windows-latest` matrix.
- **Single-Source Versioning:** CLI help, hero banners, `/help`, and `QTR-REPORT.md` now derive `v<version>` directly from `Cargo.toml` (`CARGO_PKG_VERSION`).

## [0.4.0] — 2026-12-20

### Added
- **Skill Hub & Progressive Per-Sub-Agent Skill Routing (`src/skills.rs`, `src/chat.rs`, `src/shell.rs`):**
  - Standard Agent Skills `SKILL.md` support (`name:` + folded `>`/`|` `description:`).
  - Interactive `/skills` ON/OFF checklist & routing mode (`auto` | `manual`), saved in `preferences.toml`.
  - Lead receives only a compact enabled-only micro-catalog and assigns 0–1 skill (`skill` + `skill_note`) per sub-agent; full bodies never resend on `--conversation` follow-ups; tree rows display `skill:<id>` badges.
  - `/skill search <q>` (local), `/skill search --online <q>` (live `skills.sh/api/search` HTTPS), `/skill import [id]` (`~/.agents/skills` & `~/.gemini/config/skills`), `/skill install <path|https|owner/repo/skill>`, `/skill show`, `/skill new`, `/skill remove`, and `/skill enable|disable`.
- **Responsive Min/Max Terminal Engine & Instant Boot Spinner (`src/ui.rs`, `src/providers.rs`):**
  - 3-tier responsive layout (`MIN_UI_WIDTH = 52`, `MAX_UI_WIDTH = 108`) with live `TIOCGWINSZ` resize refresh and ANSI-aware truncation.
  - Instant `0.0s` startup boot spinner with parallel CLI `--version` + `agy models` probes.
- **Readable Calm High-Contrast Cards (`src/ui.rs`):**
  - Crisp white card titles, lifted slate borders (`#5C5C66`), zero-truncation 2-line skill search & online cards, `! >12KB` sorting for oversized external skills, `<query>` placeholder guard, and QT LabX crimson index IDs.

## [0.3.0] — 2026-12-20

### Added
- **Multi-CLI Auto-Discovery & Dual Picker (`src/providers.rs`):** Read-only `--version` probes for `agy`, `codex`, `claude` (Claude Code), and `gemini` (Gemini CLI), interactive Lead/Dev picker (`/engine`, `/engine claude+agy`), and safe sandboxed adapters.
- **100% Codex-Free `agy-solo` Mode (`src/engine.rs`):** Isolated `--mode plan --sandbox` `AGY-LEAD` + separate `AGY-DEV` worker sessions.
- **3-Tier Local Rust BM25 Memory Engine (`src/memory.rs`):** Per-repository persistent memory (`memory.json`, `0600`, secret-redacted) combining a 4-turn Hot Window, pure-Rust BM25 Top-3 lexical recall, and Rolling Compressed Digest within a strict ~800-token prompt budget (`/memory`, `/memory search`, `/reset`).
- **4-Level Access & Safety Ladder (`src/config.rs`, `src/shell.rs`):** `/access` & `/readonly` supporting `read-only` (default), `edit`, `auto`, and session-only Lead-delegated `full` mode with explicit confirmation and hard-locked `--sandbox` guardrails.
- **Background Dev Server Supervisor (`src/services.rs`):** `/dev` (`status`, `start`, `logs`, `popout`, `stop`) + Lead `start_service` / `stop_service` actions, dedicated `setsid` process groups, URL/TCP readiness probing, secret-redacted logs, optional Linux terminal log pop-out, and automatic shutdown on `/quit`.
- **Safe Verification Injection (`/verify`):** Runs roadmap or auto-detected checks via safe argv arrays and shares verified pass/fail results with Lead & sub-agents.
- **6 Embedded Skill Packs (`src/skills.rs`, `skills/*.md`):** `multi-round-debate`, `security-audit`, `tdd-feature`, `bug-hunt`, `ui-ux-polish`, and `release-readiness`.
- **Live Terminal UX (`src/prompt.rs`, `src/ui.rs`, `src/limits.rs`):** QT LabX visual identity, raw-TTY live `/` autocomplete palette with arrow/Tab navigation, live `agy usage` Weekly/5-Hour quota cards, bounded parallel sub-agent pool (`max 3` waves, `240s` timeout), `doctor`, `report`, `diff`, `rollback`, `--qa-gate`, `--parallel-checks`, `--fail-fast`, and quota watchdog (`exit 13`).
