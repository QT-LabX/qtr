---
id: release-readiness
description: Pre-release operational readiness, migration safety, rollback, and QA gate review
default_phase: discuss
recommended_subagents: 2
---

# Release Readiness Skill Pack

Operational pre-flight checklist separating verified local automated checks from unverified live rollout gates.

## Specialist Lanes

1. **`release-prep` — Release Preparation:**
   - Check exact release SHA tracking, build artifacts, container/entrypoint configs, environment validation, and migration safety.
   - Verify secrets are never baked into artifacts, logs, or default configs.
2. **`ops-qa` — Operational QA:**
   - Verify health/readiness probes, graceful shutdown hooks, rate limits, error handling, and rollback/backup procedures.
   - Identify external sign-off gates (cloud/ops, legal/privacy, finance/tax, real-device, customer acceptance).

## Gate Reporting Rules

- Never mark a live, staging, database, or external approval gate as verified based only on unit tests.
- Clearly distinguish **PASS (local automated checks)** from **BLOCKED / UNVERIFIED (external or live gates)**.
- Do not run deployment, push, or destructive migration commands.
- Never use Sinhala Unicode script (`U+0D80-U+0DFF`); use plain English or Singlish (Latin letters).
