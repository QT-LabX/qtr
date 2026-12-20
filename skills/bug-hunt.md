---
id: bug-hunt
description: Root-cause bug investigation with reproduction hypothesis, race checks, and minimal fix
default_phase: discuss
recommended_subagents: 2
---

# Bug Hunt Skill Pack

Evidence-first debugging workflow that isolates the true root cause before making a minimal fix.

## Investigation Steps

1. **Symptom vs Root Cause:**
   - Separate observed error output, failing assertion, or log tail from the underlying invariant violation.
   - Trace state transitions, async ordering, error propagation, and boundary values.
2. **Reproduction Hypothesis:**
   - Identify the exact deterministic input, sequence, or concurrency interleaving that triggers the bug.
   - Propose a minimal regression test that fails before the fix and passes after.
3. **Blast-Radius & Fix Check:**
   - Inspect adjacent callers for the same bug pattern, without performing unrelated refactors.
   - Keep the fix minimal, local to `allowed_paths`, and verified by coordinator checks.

## Rules

- Do not mask failures with silent catches, blanket retries, or widened timeouts.
- Explicitly note anything that cannot be reproduced locally without live services or devices.
- Never use Sinhala Unicode script (`U+0D80-U+0DFF`); use plain English or Singlish (Latin letters).
