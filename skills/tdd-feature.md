---
id: tdd-feature
description: Test-driven feature implementation workflow (red-green-refactor with strict scope)
default_phase: run
recommended_subagents: 2
---

# TDD Feature Skill Pack

Disciplined red-green-refactor delivery for a single owner-approved milestone without scope creep.

## Workflow

1. **Red — Define Failing Tests First:**
   - Translate milestone acceptance criteria into minimal unit or integration tests inside `allowed_paths`.
   - Cover the happy path plus at least one boundary/error case.
2. **Green — Minimal Implementation:**
   - Write the smallest clean code change needed to satisfy the new tests and existing contracts.
   - Do not modify unrelated modules, formatting, or dependencies outside the milestone scope.
3. **Refactor — Verify Clarity & Safety:**
   - Remove duplication introduced within your changed lines, keep types explicit, and preserve existing error handling.
   - Leave test execution and git verification to the Rust coordinator's owner-approved check commands.

## Rules

- Do not weaken, skip, or delete existing assertions to make a check pass.
- Do not fabricate test counts or claim checks passed before the coordinator runs them.
- Never use Sinhala Unicode script (`U+0D80-U+0DFF`); use plain English or Singlish (Latin letters).
