#!/usr/bin/env bash
set -euo pipefail

# Interactive visual demo for qtr (qtlabx-relay) v0.3 AGY-SOLO mode (100% Codex-free!).
# Uses a fake `agy` executable and a nonexistent `codex` binary in a disposable /tmp repo.
# Demonstrates:
#   1) `qtr doctor --engine agy-solo` (healthy without Codex installed)
#   2) Interactive session: /skills, /skill security-audit, and 3-round looping /discuss
#      with 3 parallel read-only AGY sub-agents + --conversation resume across rounds
#   3) 1-milestone `qtr run --engine agy-solo --qa-gate --commit-accepted --execute`
#   4) `qtr report` generating QTR-REPORT.md

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DEMO_ROOT="$(mktemp -d /tmp/qtr-agy-solo-demo.XXXXXX)"
REPO="$DEMO_ROOT/repo"
STATE="$DEMO_ROOT/state"
BIN="$DEMO_ROOT/bin"
CFG="$DEMO_ROOT/roadmap.toml"
REPORT="$DEMO_ROOT/QTR-REPORT.md"

cleanup_msg() {
  echo ""
  echo "Demo files kept for inspection at: $DEMO_ROOT"
  echo "Remove when done: rm -rf \"$DEMO_ROOT\""
}
trap cleanup_msg EXIT

mkdir -p "$REPO/src" "$STATE" "$BIN"
git -C "$REPO" init -b main >/dev/null
git -C "$REPO" config user.email "demo@example.invalid"
git -C "$REPO" config user.name "Demo User"
cat > "$REPO/Cargo.toml" <<'TOML'
[package]
name = "solo-demo-app"
version = "0.1.0"
edition = "2024"
TOML
cat > "$REPO/src/auth.rs" <<'RS'
pub fn is_authorized(role: &str) -> bool {
    role == "admin"
}
RS
git -C "$REPO" add .
git -C "$REPO" commit -m "initial solo demo commit" >/dev/null

cat > "$BIN/fake-agy" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "1.6.1 (agy-solo demo)"
  exit 0
fi
if [ "${1:-}" = "usage" ]; then
  echo '{"used_percent":22.0,"remaining_percent":78.0,"reset_at":"in 3h 40m","label":"Gemini Helium (demo)"}'
  exit 0
fi
mode=""
conv=""
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --mode) mode="$arg" ;;
    --conversation) conv="$arg" ;;
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done

if [ "$mode" = "plan" ]; then
  sleep 0.25
  if echo "$prompt" | grep -q "reviewing AGY sub-agent outputs"; then
    if echo "$prompt" | grep -q "(round 1/3)"; then
      cat <<'JSON'
{"conversation_id":"solo-lead-r1","status":"SUCCESS","response":"```json\n{\"action\":\"follow_up\",\"reply\":\"Round 1 complete. Drilling into tenant revocation and negative tests in Round 2.\",\"follow_ups\":[{\"index\":1,\"message\":\"Trace cross-tenant ID reuse and token revocation.\"},{\"index\":2,\"message\":\"Confirm log redaction for tokens and PII.\"},{\"index\":3,\"message\":\"Specify 2 minimal negative auth unit tests.\"}]}\n```","usage":{"total_tokens":110,"thinking_tokens":20},"denied_actions":[]}
JSON
    elif echo "$prompt" | grep -q "(round 2/3)"; then
      cat <<'JSON'
{"conversation_id":"solo-lead-r2","status":"SUCCESS","response":"```json\n{\"action\":\"follow_up\",\"reply\":\"Round 2 complete. Asking auth-rls to finalize acceptance criteria for Round 3.\",\"follow_ups\":[{\"index\":1,\"message\":\"Summarize the single highest-priority fix and check command.\"}]}\n```","usage":{"total_tokens":115,"thinking_tokens":18},"denied_actions":[]}
JSON
    else
      cat <<'JSON'
{"conversation_id":"solo-lead-r3","status":"SUCCESS","response":"```json\n{\"action\":\"conclude\",\"reply\":\"3-round AGY-Solo security-audit complete!\\n- Verified facts: is_authorized checks role == admin only (no tenant scope yet).\\n- Recommended fix: require tenant_id + non-empty role match, add negative tests.\\n- Unverified: live database RLS and production gateway config (not inspected locally).\",\"follow_ups\":[]}\n```","usage":{"total_tokens":130,"thinking_tokens":24},"denied_actions":[]}
JSON
    fi
  elif echo "$prompt" | grep -q "QA Gate reviewer"; then
    cat <<'JSON'
{"conversation_id":"solo-qa-iso","status":"SUCCESS","response":"{\"verdict\":\"PASS\",\"summary\":\"Tenant check clean, negative tests added, zero scope drift.\",\"findings\":[\"src/auth.rs updated minimally\",\"No secrets or unsafe code introduced\"]}","usage":{"total_tokens":85,"thinking_tokens":12},"denied_actions":[]}
JSON
  elif echo "$prompt" | grep -q "read-only technical lead reviewing bounded evidence"; then
    cat <<'JSON'
{"conversation_id":"solo-lead-rev","status":"SUCCESS","response":"```json\n{\"decision\":\"ACCEPT\",\"milestone_id\":\"M01-tenant-auth\",\"summary\":\"Verified tenant scope check, QA gate PASS, and coordinator check PASS.\",\"revision_instructions\":null,\"next_milestone_id\":null}\n```","usage":{"total_tokens":95,"thinking_tokens":14},"denied_actions":[]}
JSON
  elif echo "$prompt" | grep -q "Select exactly ONE milestone"; then
    cat <<'JSON'
{"conversation_id":"solo-lead-plan","status":"SUCCESS","response":"```json\n{\"milestone_id\":\"M01-tenant-auth\",\"rationale\":\"Harden tenant authorization first under security-audit skill.\"}\n```","usage":{"total_tokens":75,"thinking_tokens":10},"denied_actions":[]}
JSON
  elif [ -n "$conv" ]; then
    echo "{\"conversation_id\":\"$conv\",\"status\":\"SUCCESS\",\"response\":\"Resumed $conv: confirmed edge-case check and minimal negative test coverage.\",\"usage\":{\"total_tokens\":90,\"thinking_tokens\":14},\"denied_actions\":[]}"
  elif echo "$prompt" | grep -q "Your name: auth-rls"; then
    echo '{"conversation_id":"solo-sa-1","status":"SUCCESS","response":"auth-rls: is_authorized lacks tenant_id matching; reject empty or mismatched tenants.","usage":{"total_tokens":95,"thinking_tokens":16},"denied_actions":[]}'
  elif echo "$prompt" | grep -q "Your name: input-secrets"; then
    echo '{"conversation_id":"solo-sa-2","status":"SUCCESS","response":"input-secrets: validate role allowlist and never echo caller headers in errors.","usage":{"total_tokens":90,"thinking_tokens":15},"denied_actions":[]}'
  else
    echo '{"conversation_id":"solo-sa-3","status":"SUCCESS","response":"negative-qa: add tests for wrong tenant, empty role, and non-admin caller.","usage":{"total_tokens":88,"thinking_tokens":13},"denied_actions":[]}'
  fi
else
  sleep 0.25
  cat > src/auth.rs <<'RS'
pub fn is_authorized(role: &str, user_tenant: &str, target_tenant: &str) -> bool {
    !user_tenant.is_empty() && user_tenant == target_tenant && role == "admin"
}

#[cfg(test)]
mod tests {
    use super::is_authorized;

    #[test]
    fn allows_matching_tenant_admin_and_denies_wrong_tenant() {
        assert!(is_authorized("admin", "t-1", "t-1"));
        assert!(!is_authorized("admin", "t-1", "t-2"));
        assert!(!is_authorized("admin", "", ""));
        assert!(!is_authorized("viewer", "t-1", "t-1"));
    }
}
RS
  echo '{"conversation_id":"solo-dev-1","status":"SUCCESS","structured_output":{"milestone_id":"M01-tenant-auth","status":"done","summary":"Added tenant_id check and negative unit tests in src/auth.rs","claimed_files":["src/auth.rs"],"blocker":null},"usage":{"total_tokens":140,"thinking_tokens":20},"denied_actions":[]}'
fi
EOF

chmod +x "$BIN/fake-agy"

cat > "$CFG" <<TOML
worktree_path = "$REPO"
expected_branch = "main"
state_dir = "$STATE"
allow_local_commit = true

[engine]
mode = "agy-solo"

[budgets]
max_milestones_per_run = 1
max_codex_plans = 1
max_codex_reviews_per_milestone = 1
max_agy_corrections = 1
max_model_calls = 8
wall_clock_timeout_secs = 60
command_timeout_secs = 30

[codex]
bin = "/nonexistent/codex"

[agy]
bin = "$BIN/fake-agy"
model = "gemini-helium"
effort = "medium"
high_effort = "high"
mode = "accept-edits"
sandbox = true

[agy_lead]
bin = "$BIN/fake-agy"
model = "gemini-helium"
effort = "high"
mode = "plan"
sandbox = true

[[milestones]]
id = "M01-tenant-auth"
title = "Enforce tenant check in auth helper"
goal = "Require matching non-empty tenant_id in src/auth.rs with negative unit tests."
instructions = "Update is_authorized in src/auth.rs to verify tenant matching and add unit tests."
allowed_paths = ["src/auth.rs"]
qa_gate = true

[[milestones.checks]]
name = "Check tenant test"
program = "grep"
args = ["-q", "allows_matching_tenant_admin_and_denies_wrong_tenant", "src/auth.rs"]
TOML

export PATH="$HOME/.cargo/bin:$PATH"
cargo build --quiet --manifest-path "$PROJECT_DIR/Cargo.toml"
RUNNER="$PROJECT_DIR/target/debug/qtr"

echo "=== [1/4] Doctor Check (AGY-Solo, zero Codex binary) ==="
"$RUNNER" doctor \
  --worktree "$REPO" \
  --state-dir "$STATE" \
  --engine agy-solo \
  --codex-bin /nonexistent/codex \
  --agy-bin "$BIN/fake-agy"

echo ""
echo "=== [2/4] Interactive 3-Round Looping Security Debate (AGY-Solo) ==="
printf "/skills\n/skill security-audit\n/discuss 3 audit src/auth.rs tenant authorization\n/quit\n" | "$RUNNER" \
  --worktree "$REPO" \
  --state-dir "$STATE" \
  --engine agy-solo \
  --codex-bin /nonexistent/codex \
  --agy-bin "$BIN/fake-agy" \
  --execute

echo ""
echo "=== [3/4] Milestone Build + Isolated QA Gate + Local Commit (AGY-Solo) ==="
"$RUNNER" run \
  --config "$CFG" \
  --skill security-audit \
  --qa-gate \
  --commit-accepted \
  --show-quota \
  --execute

echo ""
echo "=== [4/4] Export Markdown Report ==="
"$RUNNER" report \
  --worktree "$REPO" \
  --state-dir "$STATE" \
  --out "$REPORT"
echo "--- QTR-REPORT.md ---"
cat "$REPORT"
