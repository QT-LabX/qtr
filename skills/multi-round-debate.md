---
id: multi-round-debate
description: Bounded 1-5 round architecture and QA debate between Lead (Codex or AGY-Lead) and parallel AGY sub-agents
default_phase: discuss
recommended_subagents: 3
---

# Multi-Round Debate Skill (Lead <-> AGY Sub-Agents)

This skill defines how `qtr` (`qtlabx-relay`) coordinates a bounded **multi-round technical review and planning debate** (1-5 rounds, up to 4 parallel read-only AGY sub-agents) in either `dual` (`Codex` Lead) or `agy-solo` (`AGY-LEAD`) mode.

## Roles

- **Lead (`Codex` read-only OR `AGY-LEAD` in `--mode plan --sandbox`):** owns the debate loop, challenges weak assumptions, asks targeted follow-up questions per sub-agent (`--conversation <id>`), and writes the final owner-facing synthesis.
- **AGY sub-agents (`--mode plan --sandbox`, read-only):** answer independently in parallel without running Bash/shell commands or editing files.
- **`qtr` (Rust coordinator):** enforces round caps (`1..=5`), sub-agent caps (`<= 4`), timeouts, secret redaction, conversation isolation, and permission review gates.

## Round Progression Protocol

1. **Round 1 — Baseline & Context:** Ask each specialist sub-agent for initial findings, risks, and unknowns within their role.
2. **Round 2 — Challenge & Gaps:** Push back on vague claims, date/count drift, and missing evidence. Ask what must be verified directly before coding.
3. **Round 3 — Cross-Check & Trade-offs:** Share conflicting points between sub-agents (e.g., Security vs. Product/UX) and ask each to refine their recommendation.
4. **Round 4 — Concrete Acceptance Criteria & QA:** Require testable acceptance criteria, rollback paths, and explicit verification commands.
5. **Round 5 / Final Synthesis (`conclude`):** Separate **verified facts** from **unverified assumptions**, list ordered implementation phases, and highlight remaining owner decisions.

## Safety Rules

- Never fabricate shell, test, or database verification results.
- Keep discussion sub-agents and `AGY-LEAD` strictly read-only (`--mode plan --sandbox`).
- Never bypass `--sandbox` or pass `--dangerously-*` flags.
- Never use Sinhala Unicode script (`U+0D80-U+0DFF`); use plain English or Singlish (Latin letters).
