# QTR — Project Audit & Future Roadmap

> **Scope & honesty note.** This is an *internal engineering audit* of `qtr` (`qtlabx-relay`) at **v0.6.4** (Phase 1 status updated for **v0.7.0**), based on direct source inspection, repo metrics, and the local verification suite (`cargo fmt`, `clippy -D warnings`, `cargo test`, release build). It is **not** an independent third-party security audit or penetration test. Items marked **[unverified]** could not be confirmed on this machine (Linux/Fedora only).

---

## 1. Snapshot

| Metric | Value |
| :--- | :--- |
| Language / edition | Rust 2024 |
| Source size | ~26.7k lines (`src/` + `tests/`) |
| Largest files | `shell.rs` 5.4k · `workflow.rs` 2.3k · `ui.rs` 2.0k · `prompt.rs` 1.3k · `chat.rs` 1.2k |
| Tests | 92 (44 unit + 48 integration; integration is Unix-only) |
| Runtime deps | `serde`, `serde_json`, `toml` (+ `libc` on Unix) — intentionally minimal |
| `unsafe` sites | 14, all libc FFI under `#[cfg(unix)]` |
| External binaries used | `git`, `curl`, AI CLIs (`agy`, `codex`, `claude`, `gemini`), `osascript`/`taskkill` per OS |
| CI | `ubuntu` + `macos` + `windows` matrix (macOS/Windows **never yet run**) |
| Release | Tag-triggered 3-OS archives + `SHA256SUMS.txt` |

### What is already strong
- Zero shell interpolation (argv arrays only); `--sandbox` always on; no `--dangerously-*`/`--yolo`; no auto `git push`.
- Secret redaction before logs, checkpoints, and memory.
- Fail-closed worktree lock, scope verification via `git status --porcelain=v1 -z`.
- Local BM25 memory with a hard token cap and zero extra LLM calls.
- Update checker is opt-out, cached 24h, and never replaces the binary.

### Phase 1 status (v0.7.0)
| ID | Status |
| :--- | :--- |
| B-02 per-provider prefs | **Done** — `lead_models` per provider; legacy slot is family-checked |
| B-03 stale locks | **Done** — liveness reported; reclaimed only via explicit `qtr doctor --fix` (runs never auto-delete) |
| C-06 audit/deny | **Added** (`security.yml`, `deny.toml`, Dependabot) — **[unverified]** until first CI run |
| C-07 MSRV | **Declared** `1.88` + CI job — **[unverified]**: 1.88 toolchain not installed locally |
| F-17 completions | **Done** |
| F-18 `doctor --fix` | **Done** (stale locks + corrupt prefs) |
| B-01 first macOS/Windows CI run | **Partially verified** — `ubuntu-latest`, `macos-latest`, `MSRV (1.88)`, and `Security` (5/5) all green; `windows-latest` clippy green, `cargo test` fix (`src/detect.rs` path separators) ready in v0.8.0 |

### Phase 2 status (v0.8.0)
| ID | Status |
| :--- | :--- |
| B-04 / F-32 cross-platform tests | **Added** (`tests/cross_platform.rs`, bash-free pure Rust) — runs on all 3 OSes |
| F-06 SBOM + build provenance | **Added** in `.github/workflows/release.yml` (CycloneDX SBOM + keyless Sigstore attestation) — **[unverified]** until next `v*` tag |
| F-28 Homebrew / Scoop / Cargo | **Added** templates in `packaging/` (`homebrew/qtr.rb`, `scoop/qtr.json`, `README.md`) |
| C-01 split `shell.rs` | **Started** — extracted `shell/help.rs`, `shell/models.rs`, `shell/memory_ui.rs` (zero behavior change) |

### Phase 3 status (v0.9.0 / hardened in v0.9.1)
| ID | Status |
| :--- | :--- |
| F-01 hash-chained audit log | **Hardened (v0.9.1)** (`src/audit.rs`, pure-Rust SHA-256, length-prefixed hash, fail-closed on corrupt log, `qtr audit verify/tail`, `doctor`, `workflow`) |
| F-02 policy-as-code | **Hardened (v0.9.1)** (`src/policy.rs`, nested `.env` blocking, real `git diff --numstat` `max_diff_lines`, `require_checks`, `forbidden_commands`, all provider `allowed_models`) |
| F-08 provider fail-over | **Hardened foundation (v0.9.1)** (`src/failover.rs`, strict HTTP 429 matching, Claude/Gemini/AGY audit logging; auto-retry swap loop remains follow-up) |
| F-16 git worktree isolation | **Hardened (v0.9.1)** (`src/worktree.rs`, lossless `OsStr` args, `.gitignore` hint, empty-dir cleanup, dry-run by default, audited) |
| F-24 GitHub PR integration | **Hardened (v0.9.1)** (`src/github_pr.rs`, defense-in-depth redaction, explicit `--head`, fails closed on broken audit chain) |

---

## 2. Findings (current issues)

Severity: **P0** blocks users · **P1** real bug/risk · **P2** quality/maintainability · **P3** polish.

### Fixed in this audit pass (v0.6.4)
| ID | Sev | Finding | Fix |
| :--- | :--- | :--- | :--- |
| A-01 | **P1** | **Model leak across engines.** `prefs.lead_model` is a single shared slot; a Gemini model saved under AGY-Lead was applied to `codex_cfg.model`, so the UI showed `CODEX · gemini-helium` and Codex could be invoked with an invalid model. | Startup now applies a saved lead model only if it matches the active engine (`is_openai_model_id`). OpenAI ids → Codex; others → AGY-Lead. |
| A-02 | **P1** | **Windows CI likely red.** Raw-TTY helpers in `prompt.rs` are `#[cfg(unix)]`, leaving dead code/unused imports on Windows under `-D warnings`. | `#![cfg_attr(not(unix), allow(dead_code, unused_imports))]` in `prompt.rs`. |
| A-03 | **P3** | `needless_return` risk on Windows in `platform::state_base_dir`. | Rewritten as a single expression. |

> A-02/A-03 are **[unverified]** until the first real Windows CI run (no Windows toolchain is installed locally).

### Open — P0/P1
| ID | Sev | Finding | Recommendation |
| :--- | :--- | :--- | :--- |
| B-01 | **P0** | macOS & Windows builds have never compiled. Expect a few first-run fixes. | Push, watch the matrix, fix forward. Add `cargo check --target` for both in a pre-push script. |
| B-02 | **P1** | **Single shared `lead_model`/`lead_effort` pref** still conflates providers (Codex, AGY, Claude, Gemini). A-01 only filters on read. | Store prefs per provider: `lead.codex.model`, `lead.agy.model`, … |
| B-03 | **P1** | **Stale lock files** (`worktree-*.lock`) fail closed and need manual deletion; the lock stores the PID but liveness is never checked. | On `LockHeld`, read PID; if the process is dead, offer to reclaim (with confirmation). |
| B-04 | **P1** | **Windows has no integration tests** (all use `#!/usr/bin/env bash` fakes, gated `#![cfg(unix)]`). Process-tree kill, `PATHEXT` shim resolution, and path handling are untested. | Rewrite fake CLIs as a tiny cross-platform Rust helper binary (`qtr-fake-cli`) used by tests. |
| B-05 | **P1** | **Windows UX is degraded**: no raw-TTY `/` palette/arrow keys; plain line input only. | Adopt a console abstraction (`crossterm`) *behind* `#[cfg(windows)]` only, keeping the proven Unix path untouched. |
| B-06 | **P1** | **Update trust model is thin.** `qtr update` only prints commands; no checksum/signature verification of a downloaded asset (there is no in-app installer, by design). | If self-update is added, require SHA-256 verification + (ideally) signed releases (Sigstore/minisign). |

### Open — P2/P3
| ID | Sev | Finding | Recommendation |
| :--- | :--- | :--- | :--- |
| C-01 | P2 | `shell.rs` is 5.4k lines; `workflow.rs` 2.3k; ~12 `#[allow(clippy::too_many_arguments)]`. Hard to review and test. | Split into `shell/{commands,chat,picker,access}.rs`; pass a `SessionState` struct instead of 10+ args. |
| C-02 | P2 | Unit-test coverage is thin in `shell.rs`/`workflow.rs`; behaviour is covered mostly by integration tests. `is_openai_model_id` has no dedicated test. | Extract pure logic (model selection, picker parsing) into testable functions. |
| C-03 | P2 | `curl` is a hard external dependency (update check, skills search/install). Windows 10+ ships `curl.exe`; older systems may not. `[unverified]` on Windows. | Detect `curl`; give a clear message, or add an optional pure-Rust HTTPS client behind a feature flag. |
| C-04 | P2 | Up to ~55 `unwrap`/`expect` calls (count includes test modules; not individually triaged). | Triage; replace non-test ones on I/O paths with `RunnerError`. |
| C-05 | P2 | `unsafe` blocks are FFI-only but should carry `// SAFETY:` comments. **[not audited per site]** | Add SAFETY comments; consider `rustix`/`nix` to shrink `unsafe`. |
| C-06 | P2 | No dependency/supply-chain scanning (`cargo audit`/`cargo deny` not installed or in CI). | Add `cargo audit` + `cargo deny` jobs and Dependabot. |
| C-07 | P2 | `Cargo.lock` is committed (good) but there is no MSRV policy; edition 2024 requires a recent toolchain. | Declare `rust-version` in `Cargo.toml` and test it in CI. |
| C-08 | P3 | Hardcoded model catalogs (Codex/AGY/Gemini) go stale. | Fetch live lists when the CLI exposes them (`agy models` already used); allow a user `models.toml` override. |
| C-09 | P3 | Static dead-code allowances (`#[allow(dead_code)]`) in `state.rs`, `ui.rs`, `process.rs`. | Remove or wire up. |
| C-10 | P3 | `README` documents behaviour well, but there is no man page / shell completions. | Generate completions (`bash/zsh/fish/pwsh`) from the argument table. |
| C-11 | P3 | Update banner is only checked in live interactive mode; the 24h cache lives in the config dir, not the state dir (intentional, but undocumented outside README). | Document in `SECURITY.md` (data touched, opt-out). |

---

## 3. Futuristic feature roadmap

Grouped by theme, with a rough value/effort estimate (**V** value, **E** effort: S/M/L/XL). Ordered inside each group by recommended priority.

### 3.1 Trust, safety & governance (enterprise-ready)
| # | Feature | Why it matters | V/E |
| :-- | :--- | :--- | :-- |
| F-01 | **Signed tamper-evident audit log** (hash-chained JSONL of every prompt, command, diff, approval) | Compliance, post-incident forensics, "prove what the AI did" | H / M |
| F-02 | **Policy-as-code** (`qtr.policy.toml`: allowed paths, forbidden commands, max diff size, required checks, model allowlist) enforced by Rust, not by prompts | Team-wide guardrails; auditable | H / M |
| F-03 | **Per-action approval UI** with risk scoring (path sensitivity, secrets nearby, network) and "always allow for this repo" memory | Safer `auto`/`full` access | H / M |
| F-04 | **OS-level sandboxing for checks/dev servers** (Landlock/seccomp on Linux, `sandbox-exec` on macOS, Job Objects on Windows) | Defense-in-depth beyond CLI sandboxes | H / XL |
| F-05 | **Secret scanner pre-flight** (block prompts/diffs containing credentials; integrate gitleaks-style rules) | Prevents leakage to model providers | H / M |
| F-06 | **Signed releases + SLSA provenance + SBOM** (cosign/minisign, `cargo cyclonedx`) | Supply-chain trust; enables safe self-update | H / M |

### 3.2 Intelligence & orchestration
| # | Feature | Why it matters | V/E |
| :-- | :--- | :--- | :-- |
| F-07 | **Auto model router** — pick Lead/Dev/effort per task from cost, quota, and past success rates | Saves quota, improves quality | H / L |
| F-08 | **Provider fail-over** — if a CLI hits quota/rate limit mid-run, resume the milestone on the next provider with the ledger as context | Long runs never stall (you already track quota) | H / M |
| F-09 | **Quota-aware scheduling** — defer heavy debates until a reset window; show "best time to run" | Uses `agy usage` data you already parse | M / S |
| F-10 | **Code-aware memory** — add symbol/AST index (tree-sitter) to BM25 for repo-structure recall, still local and token-capped | Better context with fewer tokens | H / L |
| F-11 | **Debate quality scoring** — measure disagreement/convergence across sub-agents; stop early when converged | Cuts wasted rounds | M / M |
| F-12 | **Self-healing loops** — on failed checks, auto-bisect the failing hunk and propose the minimal fix | Faster green builds | M / L |
| F-13 | **Multi-repo / monorepo workspaces** — one session coordinating several worktrees with cross-repo checks | Real-world enterprise setups | M / L |

### 3.3 Developer experience
| # | Feature | Why it matters | V/E |
| :-- | :--- | :--- | :-- |
| F-14 | **Full-screen TUI dashboard** (`ratatui`): live agents tree, quota gauges, logs, diff viewer | Matches the "pro-level" polish goal | H / L |
| F-15 | **Time-travel & replay** — snapshot every milestone, replay a run, diff two runs | Debuggable AI workflows | M / L |
| F-16 | **Git worktree isolation per milestone** (auto `git worktree add`, merge on accept) | Safe parallel milestones, easy rollback | H / M |
| F-17 | **Shell completions + man page** (bash/zsh/fish/PowerShell) | Table-stakes CLI UX | M / S |
| F-18 | **`qtr doctor --fix`** to auto-repair stale locks, missing CLIs, bad prefs | Fewer support questions | M / S |
| F-19 | **Cost & usage analytics** (`qtr stats`): tokens, calls, time per milestone/provider, exportable CSV/JSON | Visibility into spend | M / M |
| F-20 | **Theme system** (light/dark/high-contrast/colour-blind palettes; `NO_COLOR` respected) | Accessibility | M / S |
| F-21 | **Localization** (English + Sinhala UI text) — note: AI output rule currently forbids Sinhala script | Local-market friendliness | L / M |

### 3.4 Ecosystem & integrations
| # | Feature | Why it matters | V/E |
| :-- | :--- | :--- | :-- |
| F-22 | **MCP server mode** (`qtr mcp`) exposing plan/run/status as tools to other agents/IDEs | Composability in the agent ecosystem | H / M |
| F-23 | **IDE extension** (VS Code / JetBrains): approve milestones, view diffs, live quota | Meets users where they code | M / L |
| F-24 | **GitHub/GitLab integration** — open PR per accepted milestone, post QA report as a comment, respond to review comments | Closes the delivery loop | H / L |
| F-25 | **CI mode** (`qtr ci`): headless, deterministic, JSON output, exit codes for pipelines | Use in pipelines safely | M / M |
| F-26 | **Plugin/hook system** (`pre-run`, `post-accept`, custom checks as argv-only manifests) | Extensibility without forking | M / M |
| F-27 | **Skill registry with signing & versioning** (verified publishers, pinned versions, update notices) | Safer skill supply chain | M / L |
| F-28 | **Package-manager distribution** — Homebrew tap, Scoop/Winget, AUR, `cargo install`, `.deb`/`.rpm` | Easy install & update | H / M |
| F-29 | **Web/remote dashboard** (read-only, local-first, optional tunnel) to monitor long runs from a phone | Long unattended runs | M / L |

### 3.5 Reliability & scale
| # | Feature | Why it matters | V/E |
| :-- | :--- | :--- | :-- |
| F-30 | **Crash-safe journaling & auto-resume prompts** (offer `--resume` after crash/timeout) | Today resume is explicit-only | M / M |
| F-31 | **Property/fuzz tests** for parsers (`porcelain -z`, JSON envelopes, SKILL.md frontmatter, redaction) | Hardens untrusted-input paths | M / M |
| F-32 | **Deterministic record/replay test harness** for provider CLIs (`qtr-fake-cli`) | Enables Windows/macOS integration tests (see B-04) | H / M |
| F-33 | **Telemetry-free crash reports** (opt-in local bundle: redacted logs + versions) | Easier bug reports without data collection | L / S |

---

## 4. Recommended sequencing

```
Phase 1  (stabilize, ~1 week)     B-01 first CI run → fix-forward, B-03 stale-lock reclaim, B-02 per-provider prefs,
                                  C-06 cargo-audit/deny, C-07 MSRV, F-17 completions, F-18 doctor --fix
Phase 2  (credibility, ~2-3 wk)   B-04/F-32 cross-platform fake CLI + Windows tests, F-06 signed releases + SBOM,
                                  F-28 Homebrew/Scoop/cargo-install, C-01 split shell.rs
Phase 3  (power features)         F-02 policy-as-code, F-01 audit log, F-08 provider fail-over, F-16 worktree isolation,
                                  F-24 GitHub PR integration
Phase 4  (differentiators)        F-14 TUI, F-22 MCP server, F-07 model router, F-10 code-aware memory, F-04 OS sandboxing
```

## 5. Verification matrix (v0.9.1)

| Check | Result |
| :--- | :--- |
| `cargo fmt --check` | **PASS** |
| `cargo clippy --all-targets -- -D warnings` | **PASS (0 warnings)** |
| `cargo test` | **114/114 PASS** (57 unit + 6 cross-platform + 51 Unix integration) |
| `cargo build --release` | **PASS** (`qtr 0.9.1`) |
| Config validation | **PASS** (`packaging/scoop/qtr.json` + 4 `.github/**/*.yml` valid) |
| macOS / Windows `v0.9.1` compile & test | **Pending CI** — verified on push via 3-OS GitHub Actions matrix |
| `release.yml` SBOM & Sigstore provenance | **Pending CI** — verified on `v0.9.1` tag push |
| Live provider calls (`claude`, `gemini`) | Contract/mock-tested only; no real accounts used |
