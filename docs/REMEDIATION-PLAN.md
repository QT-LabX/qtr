# QTR audit remediation plan

## Starting point

Scope covers all 28 findings in `PRODUCTION-READINESS-AUDIT.md`. The working tree contains existing user changes and partial P0 fixes. Preserve them and validate their behavior before building on them. The original audit is a snapshot, so re-check each finding against the current code before marking it resolved.

Current partial changes include service confirmation, a subprocess deadline, an in-memory workflow policy snapshot with checkpoint identity, and candidate fingerprints. None alone closes its complete P0 finding. In particular, candidate verification and commit are separate operations, checks still run on the host, and platform-specific cleanup remains unverified.

## Phase 1 — P0 execution and acceptance boundaries

**Findings:** B01–B05. Dependency: this phase comes before unattended production use.

1. **B01, host service authority.** Bind each owner approval to the resolved executable and its identity, exact argv, canonical cwd, effective environment and session. Revalidate before spawn. Treat repo-provided service definitions and model output as untrusted. Confirm directly per action or enforce an explicitly scoped owner policy. Check race conditions, modified manifests, changed executable, full mode, TTY and non-TTY flows.
2. **B02, isolated milestone checks.** Define owner-approved check policy and a platform-specific isolation interface. Provide read-only candidate inputs, a separate writable scratch area, minimal explicit environment and controlled network access. Fail closed when the configured isolation is unavailable. Verify checks cannot mutate the accepted candidate or access unapproved paths, credentials and network. Preserve usable build caches through explicit grants. Establish Linux, macOS and Windows support based on tested isolation capabilities rather than claiming equivalent protection without evidence.
3. **B03, bounded subprocess lifecycle.** Review the existing absolute deadline and add independent idle deadline semantics. Cover spawn, stdin, stdout/stderr, cancellation, cleanup and descendants. Handle processes retaining pipes, signal-resistant children, continuously active output and full stdin. Ensure detached threads and child trees do not accumulate. Test timing with tolerances and platform-specific cleanup.
4. **B04, immutable policy and authorization.** Store a trusted owner-approved policy outside model-writable workspace for the run/session. Use one authorization layer before workflow, interactive, package and service side effects. Bind policy identity and action grants to checkpoints and approvals. Handle absent, changed and legacy policies explicitly. Test mutation during execution, resume and noninteractive commands.
5. **B05, candidate integrity.** Define a lossless candidate snapshot including file contents, modes, symlinks, untracked paths, index and starting HEAD. Bind checks and review to the snapshot. Revalidate on resume and before acceptance. Create a commit from the verified tree using isolated index and atomic ref update, with explicit handling of hooks and concurrent changes. Preserve user index and recover cleanly from failure. Test mutations during checks, review, staging, hooks and concurrent commits.

**Exit gate:** adversarial regression tests pass for all five findings. Audit the implementation again, including remaining race windows and old checkpoint compatibility. Run locked formatting, Clippy, tests and release build. GitHub CI and platform-specific evidence must be recorded separately. A missing OS isolation backend blocks claims for that OS.

## Phase 2 — state, recovery and parallel work

**Findings:** H01, H02, H06, H07, H08, H13.

- Count tracked and untracked text changes and define explicit handling of binary, ignored and unmeasurable files. Fail closed when a configured limit cannot be checked.
- Verify process-tree cleanup across timeout, cancellation, exit and crashes on supported OSes. Integrate with Phase 1's lifecycle tests.
- Isolate concurrent writers in separate worktrees or serialize them. Validate dependency ordering and reconcile partial attempts before retries.
- Journal workflow state transitions and commit identity. Recover after a crash before staging, after staging, after commit and before checkpoint persistence. Use a shared worktree lock for all writers.
- Make state reads distinguish absent, invalid and corrupt files. Version formats, preserve backups, surface write failures and synchronize concurrent updates. Test legacy state migration and disk-full behavior.
- Preserve filesystem path identity and validate canonical containment and symlink behavior. Test non-UTF-8 paths on Unix and applicable Windows path semantics.

**Exit gate:** fault-injection and concurrency tests prove recovery without silently losing user data or accepting out-of-scope changes. Platform-specific tests run on each claimed OS.

## Phase 3 — providers, secrets and services

**Findings:** H03, H05, H09, H10, H12, M02, M03, M10.

- Build a tested provider/version capability matrix and enforce tool, filesystem, network and credential permissions independently of prompt instructions. Reject unsupported configurations.
- Constrain package helper actions and sources through Phase 1 authorization and isolation. Define the argv separator and exact forwarding semantics. Redact command displays and log action outcomes.
- Map secrets and user data through prompts, CLI arguments, child environments, state, attachments, exports and logs. Add bounded retention, cleanup and OS-specific private file handling. Test with synthetic secrets.
- Implement service starting, ready, unhealthy and exited states using explicit health probes. Bound log records and storage. Test port races and large log lines.
- Enforce run-wide time, cost, token and concurrency budgets including retries. Define unknown-usage and provider fallback behavior.
- Validate profile file size, identifiers and skill references. Show configuration errors. Pin approved external skill content and record provenance.

**Exit gate:** synthetic-provider and isolated service tests pass. Real-provider smoke tests use scoped credentials and synthetic repositories. Supported provider versions, data exposure and limitations are documented from observed results.

## Phase 4 — audit trail, diagnostics and operational readiness

**Findings:** H04, M01, M04, M09.

- Serialize audit writes, detect corruption, handle disk failure and define durability, rotation and retention. Add optional independently retained audit evidence where required. Ensure mandatory events fail closed.
- Preserve bounded diagnostic output and make truncation visible. Parse required structured results without silently discarding late output.
- Use collision-safe export creation and explicit overwrite semantics.
- Emit structured lifecycle and failure events. Define operational limits, recovery steps, alerting inputs, backup/restore and incident procedures.

**Exit gate:** concurrent audit append, crash, disk-full, truncation, export collision and backup/restore tests pass. Run a recovery drill using a synthetic workspace.

## Phase 5 — release, CI and maintainability

**Findings:** H11, M05, M06, M07, M08.

- Gate releases on passing locked CI and security/license scans for the exact commit. Validate tag/version consistency, pin actions, generate checksums and provenance, update package hashes and smoke-test published-format archives.
- Test PR flow in a dedicated repository, including branch identity, permissions, draft behavior and retry handling.
- Run portable lifecycle tests on Linux, macOS and Windows, plus the declared MSRV. Record unsupported combinations and provider versions. Investigate failures instead of assuming CI is green.
- Split orchestration, authorization, state and UI along tested boundaries. Preserve command and checkpoint compatibility. Publish a current support matrix, upgrade/rollback steps and versioned audit results.

**Exit gate:** CI evidence, dependency scans, installer checks, release rollback drill and an independent final review are recorded. Close each finding only after its acceptance test passes. Any unavailable external service or platform remains explicitly unverified.

## Execution and tracking

Work phase by phase in the existing checkout. At the start of each phase, inspect current changes and add specific regression tests for its failure modes. At phase completion, run relevant checks, review every listed finding and record evidence and remaining limitations here or in the audit report. Do not claim release readiness until all five gates and supported-platform checks pass. User changes in the working tree remain part of the baseline and must be preserved.
