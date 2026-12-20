---
id: security-audit
description: Multi-specialist OWASP, auth/RBAC, tenant isolation, and secrets security audit
default_phase: discuss
recommended_subagents: 3
---

# Security Audit Skill Pack

Structured read-only security review covering authentication, authorization, tenant isolation, input validation, secret handling, and negative QA gaps.

## Specialist Lanes

1. **`auth-rls` — Auth & Tenant Isolation:**
   - Trace identity verification, session revocation, RBAC checks, and tenant/org scoping across every handler and query.
   - Flag missing server-side ownership checks, hardcoded admin identities, or cross-tenant cache/key leakage.
2. **`input-secrets` — Input & Secrets Reviewer:**
   - Check injection vectors (SQL, shell, path traversal, template, XSS), request validation limits, and CORS/CSRF boundaries.
   - Check logs, responses, error payloads, and config defaults for hardcoded credentials, tokens, or PII leakage.
3. **`negative-qa` — Security QA Reviewer:**
   - Identify missing negative tests: unauthenticated access, wrong-tenant IDs, expired/revoked tokens, replay/idempotency, and race conditions.
   - Propose concrete, minimal regression tests to verify each finding.

## Evidence Discipline

- Separate **verified findings** (directly observed in files/lines) from **hypotheses** (requiring runtime or live environment checks).
- Never invent live cloud, database RLS, or external scan results.
- Keep all edits and checks strictly inside `allowed_paths` and preserve sandbox boundaries.
- Never use Sinhala Unicode script (`U+0D80-U+0DFF`); use plain English or Singlish (Latin letters).
