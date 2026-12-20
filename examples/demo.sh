#!/usr/bin/env bash
set -euo pipefail

# Interactive visual demo for qtr (qtlabx-relay) v0.3 Dual-Engine mode (Codex + AGY).
# Uses fake `codex` and `agy` executables in a disposable /tmp repo — zero API calls, zero cost.
# Demonstrates:
#   1) Startup CLI probe (codex & agy --version)
#   2) /doctor, /skills, and /limit slash commands
#   3) Natural chat with Codex
#   4) 3-round looping debate (Codex <-> 2 parallel read-only AGY sub-agents with --conversation resume)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DEMO_ROOT="$(mktemp -d /tmp/qtr-discuss-demo.XXXXXX)"
REPO="$DEMO_ROOT/repo"
STATE="$DEMO_ROOT/state"
BIN="$DEMO_ROOT/bin"

cleanup_msg() {
  echo ""
  echo "Demo files kept for inspection at: $DEMO_ROOT"
  echo "Remove when done: rm -rf \"$DEMO_ROOT\""
}
trap cleanup_msg EXIT

mkdir -p "$REPO" "$STATE" "$BIN"
git -C "$REPO" init -b main >/dev/null
git -C "$REPO" config user.email "demo@example.invalid"
git -C "$REPO" config user.name "Demo User"
cat > "$REPO/Cargo.toml" <<'TOML'
[package]
name = "demo-service"
version = "0.1.0"
edition = "2024"
TOML
echo "# Synthetic Dual-Engine Demo Repo" > "$REPO/README.md"
git -C "$REPO" add .
git -C "$REPO" commit -m "initial demo commit" >/dev/null

cat > "$BIN/fake-codex" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "codex-cli 0.179.0 (demo)"
  exit 0
fi
prompt="$(cat)"
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done

echo '{"type":"turn.started"}'
sleep 0.2
echo '{"type":"reasoning","summary":"thinking"}'
sleep 0.2

if echo "$prompt" | grep -q "(round 1/3)"; then
  payload='{"action":"follow_up","reply":"Round 1 reviewed! Challenging both sub-agents for concrete risks and edge cases.","follow_ups":[{"index":1,"message":"Name the top 2 concrete milestones to ship safely today."},{"index":2,"message":"Give one concrete guard rail when loading custom .qtr/skills/*.md packs."}]}'
elif echo "$prompt" | grep -q "(round 2/3)"; then
  payload='{"action":"follow_up","reply":"Round 2 reviewed! Requesting final verification criteria before synthesis.","follow_ups":[{"index":1,"message":"Provide the exact acceptance checks to run after each milestone."}]}'
elif echo "$prompt" | grep -q "(round 3/3)"; then
  payload='{"action":"conclude","reply":"3-round Dual-Engine debate complete!\n- [SA-1] today-focus: baseline check -> small scoped milestone -> coordinator verification.\n- [SA-2] skills-guide: enforce MAX_SKILL_BYTES + strict frontmatter + advisory-only guidance.\n- Next: run /plan or qtr run --execute when ready!","follow_ups":[]}'
elif echo "$prompt" | grep -q "Owner: AGY ekka"; then
  payload='{"action":"discuss_with_agy","reply":"Hari! Mama AGY sub-agents dennek ekka 3-round looping discussion ekak gihin oyata complete summary eka dennam.","rounds":3,"subagents":[{"name":"today-focus","role":"Session planner","task":"Propose a tight, verified engineering focus for today."},{"name":"skills-guide","role":"AGY skills guide","task":"Explain how qtr v0.3 skill packs stay safe and modular."}],"summary_hint":null}'
else
  payload='{"action":"reply","reply":"Subha dawasak! Ada mama read-only Codex Lead widihata inne. Oyata /skills, /doctor, /discuss 3, nattham /engine agy-solo try karanna puluwan.","rounds":null,"subagents":[],"summary_hint":null}'
fi

printf '%s' "$payload" > "$out_file"
echo '{"type":"agent_message","text":"ok"}'
echo '{"type":"turn.completed","usage":{"input_tokens":60,"output_tokens":20,"total_tokens":80},"rate_limits":{"primary":{"used_percent":24.0,"resets_at":"in 3h 55m","window":"5h"}}}'
EOF

cat > "$BIN/fake-agy" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "1.6.1 (demo)"
  exit 0
fi
if [ "${1:-}" = "usage" ]; then
  echo '{"used_percent":32.0,"remaining_percent":68.0,"reset_at":"in 2h 10m","label":"Gemini Helium (demo)"}'
  exit 0
fi
conv=""
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --conversation) conv="$arg" ;;
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done

if [ -n "$conv" ]; then
  sleep 0.3
  echo "{\"conversation_id\":\"$conv\",\"status\":\"SUCCESS\",\"response\":\"Resumed ($conv): concrete checks locked — scope check, unit tests, clippy -D warnings, and secret redaction.\",\"usage\":{\"total_tokens\":140,\"thinking_tokens\":22},\"denied_actions\":[]}"
elif echo "$prompt" | grep -q "Your name: skills-guide"; then
  sleep 0.5
  echo '{"conversation_id":"demo-conv-skills","status":"SUCCESS","response":"Skill packs are YAML-frontmatter Markdown files (<=12 KB). Repo overrides live in .qtr/skills/ and never weaken sandbox or allowed_paths.","usage":{"total_tokens":160,"thinking_tokens":25},"denied_actions":[]}'
else
  sleep 0.35
  echo '{"conversation_id":"demo-conv-focus","status":"SUCCESS","response":"Start with a read-only doctor check, pick one small milestone, and require coordinator-executed tests before ACCEPT.","usage":{"total_tokens":150,"thinking_tokens":18},"denied_actions":[]}'
fi
EOF

chmod +x "$BIN/fake-codex" "$BIN/fake-agy"

export PATH="$HOME/.cargo/bin:$PATH"
cargo build --quiet --manifest-path "$PROJECT_DIR/Cargo.toml"
RUNNER="$PROJECT_DIR/target/debug/qtr"

printf "/doctor\n/skills\n/limit\nkohomada ada mokada wenne?\nAGY ekka 3-round looping discussion ekak yanna, sub agentla dennek kadala today focus saha skill packs gena katha karala mata kiyanna\n/quit\n" | "$RUNNER" \
  --worktree "$REPO" \
  --state-dir "$STATE" \
  --codex-bin "$BIN/fake-codex" \
  --agy-bin "$BIN/fake-agy" \
  --execute
