# Security Policy

## Security Architecture

`qtr` (QT LabX Relay) coordinates external AI CLIs on developer repositories with defense-in-depth guardrails:

- **Process isolation:** External AI CLIs and background dev services run as sibling processes in dedicated Unix process groups (`setsid`), never nested inside another model's sandbox.
- **Zero shell interpolation:** Every command, check, and dev service uses explicit argv arrays via `std::process::Command`.
- **Sandboxes preserved:** `qtr` enforces `--sandbox` / `--permission-mode plan` / `--sandbox read-only` and never passes `--dangerously-skip-permissions`, `--yolo`, or `--trust`.
- **Strict path & schema checks:** `allowed_paths` blocks absolute paths, `..` traversal, and wildcards; post-run verification inspects `git status --porcelain=v1 -z -uall`.
- **Private state & redaction:** Runtime state (`memory.json`, logs, checkpoints, lockfiles) is stored outside the repository under `~/.local/state/qtr/<repo-hash>/` with `0700` directory / `0600` file permissions and secret redaction.
- **Explicit escalation:** Interactive sessions default to `read-only`; unlocking `edit`, `auto`, or session-only `full` requires explicit confirmation, and `full` is never persisted across restarts.

## Reporting a Vulnerability

If you discover a security vulnerability (such as sandbox escape, argument injection, path traversal, secret leakage, or privilege escalation):

1. **Do not** open a public GitHub issue with exploit details.
2. Report it privately via **[GitHub Security Advisories](https://github.com/QT-LabX/qtr/security/advisories/new)** on `QT-LabX/qtr`, or contact QT LabX via [https://qtlabx.com](https://qtlabx.com).
3. Include reproduction steps, affected version, and impact assessment. We will acknowledge receipt and work on a verified fix promptly.
