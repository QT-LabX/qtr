# Changelog

All notable changes to `qtr` (`qtlabx-relay`) are documented in this file.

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
