# Contributing to `qtr` (QT LabX Relay)

Thank you for contributing to **`qtr`**! We welcome bug reports, provider adapter improvements, skill packs, documentation improvements, and well-tested PRs.

## Development Setup

Requirements:
- Linux / macOS with Rust stable toolchain (`rustfmt` + `clippy`)
- Git

```bash
git clone https://github.com/QT-LabX/qtr.git
cd qtr
cargo test
```

## Quality & Verification Gate

Every pull request must pass the exact CI suite with zero warnings:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

## Non-Negotiable Safety Invariants

All changes **must** preserve `qtr`'s core security model:

1. **No shell interpolation:** Always invoke external binaries with `std::process::Command` argv arrays (never `sh -c` or `bash -c` with untrusted/model strings).
2. **Preserve sandboxes & approvals:** Never pass `--dangerously-skip-permissions`, `--yolo`, `--trust`, or disable `--sandbox`. `AGY-LEAD` and `Codex` Lead modes must remain strictly read-only.
3. **Session-only delegation:** `SessionAccess::Full` must never be persisted to `preferences.toml` or auto-restored across restarts.
4. **No remote Git mutations:** `qtr` must never invoke `git push`, `git reset --hard`, or modify global Git/tool settings.
5. **Secret redaction & private state:** Redact likely secrets (`src/sanitize.rs`) before writing logs, checkpoints, or `memory.json`, and keep state files private (`0600` files in `0700` state dirs outside the target repo).
6. **Zero paid API calls in tests:** All unit and integration tests must run offline using fake sibling executables in disposable `/tmp` directories.

## Project Layout

- `src/main.rs`, `src/cli.rs` — CLI parsing & entrypoint
- `src/shell.rs`, `src/prompt.rs`, `src/ui.rs` — Interactive shell, live `/` autocomplete palette & terminal UI
- `src/chat.rs`, `src/engine.rs`, `src/providers.rs` — Lead router, multi-round sub-agent debates & multi-CLI adapters
- `src/memory.rs` — 3-tier pure-Rust BM25 per-repo memory engine
- `src/services.rs` — Background dev server supervisor (`setsid` process groups, log redaction, pop-out viewer)
- `src/workflow.rs`, `src/plan.rs`, `src/git.rs`, `src/state.rs` — Milestone execution, scope/check verification, checkpoints & safe rollback
- `src/skills.rs`, `skills/*.md` — Embedded & custom skill pack loader
- `tests/integration.rs` — End-to-end integration test suite
