#![cfg(unix)]

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestEnv {
    root: PathBuf,
    repo: PathBuf,
    state: PathBuf,
    bin: PathBuf,
}

impl TestEnv {
    fn new(name: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("qtr-test-{name}-{}-{ts}-{id}", std::process::id()));
        let repo = root.join("repo");
        let state = root.join("state");
        let bin = root.join("bin");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&bin).unwrap();

        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "test@example.invalid"]);
        run_git(&repo, &["config", "user.name", "Test User"]);
        fs::create_dir_all(repo.join("notes")).unwrap();
        fs::write(repo.join("notes/README.md"), "synthetic repo\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial synthetic commit"]);

        Self {
            root,
            repo,
            state,
            bin,
        }
    }

    fn write_script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn write_config(&self, codex_bin: &Path, agy_bin: &Path, extra_budgets: &str) -> PathBuf {
        let cfg_path = self.root.join("config.toml");
        let content = format!(
            r#"worktree_path = "{repo}"
expected_branch = "main"
state_dir = "{state}"
allow_local_commit = false

[budgets]
max_milestones_per_run = 1
max_codex_plans = 1
max_codex_reviews_per_milestone = 1
max_agy_corrections = 1
max_model_calls = 4
wall_clock_timeout_secs = 30
command_timeout_secs = 10
{extra_budgets}

[codex]
bin = "{codex}"
model = "gpt-6.1-terra"
reasoning_effort = "low"
service_tier = "standard"
complex_review_model = "gpt-6.2-sol"
sandbox = "read-only"
pass_config_overrides = false
ephemeral = true

[agy]
bin = "{agy}"
model = "gemini-helium"
effort = "medium"
high_effort = "high"
mode = "accept-edits"
sandbox = true
disable_slash_commands = true

[[milestones]]
id = "M01-greeting"
title = "Add synthetic greeting"
goal = "Create notes/greeting.txt"
instructions = "Write 'hello world' to notes/greeting.txt"
allowed_paths = ["notes/"]

[[milestones.checks]]
name = "check-greeting"
program = "grep"
args = ["-Fxq", "hello world", "notes/greeting.txt"]

[[milestones]]
id = "M02-followup"
title = "Synthetic follow-up"
goal = "Create notes/followup.txt"
instructions = "Write 'ok' to notes/followup.txt"
allowed_paths = ["notes/followup.txt"]

[[milestones.checks]]
name = "check-followup"
program = "test"
args = ["-f", "notes/followup.txt"]
"#,
            repo = self.repo.display(),
            state = self.state.display(),
            codex = codex_bin.display(),
            agy = agy_bin.display(),
        );
        fs::write(&cfg_path, content).unwrap();
        cfg_path
    }

    fn run_runner(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_qtr"))
            .args(args)
            .output()
            .expect("failed to execute qtr binary")
    }

    fn find_checkpoint(&self) -> (PathBuf, serde_json::Value) {
        let entry = fs::read_dir(&self.state)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("checkpoint-") && n.ends_with(".json"))
            })
            .expect("expected a checkpoint JSON file in state_dir");
        let raw = fs::read_to_string(&entry).unwrap();
        let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        (entry, val)
    }

    fn find_log_content(&self) -> String {
        let entry = fs::read_dir(&self.state)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".log.jsonl"))
            })
            .expect("expected a log.jsonl file in state_dir");
        fs::read_to_string(entry).unwrap()
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn standard_fake_codex(
    env: &TestEnv,
    marker: &Path,
    review_decision: &str,
    next_id_json: &str,
    tokens: u64,
) -> PathBuf {
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "codex-cli 0.179.0"
  exit 0
fi
echo "called" >> "{marker}"
prompt="$(cat)"
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if echo "$prompt" | grep -q "Select exactly ONE milestone"; then
  payload='{{"milestone_id":"M01-greeting","rationale":"first approved item","focus_notes":"stay in notes/"}}'
else
  payload='{{"decision":"{review_decision}","milestone_id":"M01-greeting","summary":"verified synthetic output","revision_instructions":{rev},"next_milestone_id":{next_id_json}}}'
fi
if [ -n "$out_file" ]; then
  printf '%s' "$payload" > "$out_file"
fi
echo '{{"type":"turn.completed","usage":{{"input_tokens":{tokens},"output_tokens":10,"total_tokens":{total}}}}}'
"#,
        marker = marker.display(),
        review_decision = review_decision,
        rev = if review_decision == "REVISE" {
            "\"Fix wording in notes/greeting.txt\""
        } else {
            "null"
        },
        next_id_json = next_id_json,
        tokens = tokens,
        total = tokens + 10,
    );
    env.write_script("fake-codex", &script)
}

fn standard_fake_agy(env: &TestEnv, marker: &Path, file_content: &str) -> PathBuf {
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "codex-cli 0.179.0"
  exit 0
fi
echo "called" >> "{marker}"
printf '%s\n' "{file_content}" > notes/greeting.txt
echo '{{"structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"updated notes/greeting.txt","claimed_files":["notes/greeting.txt"],"blocker":null}},"usage":{{"input_tokens":20,"output_tokens":5,"total_tokens":25}}}}'
"#,
        marker = marker.display(),
        file_content = file_content,
    );
    env.write_script("fake-agy", &script)
}

#[test]
fn dry_run_makes_no_model_calls() {
    let env = TestEnv::new("dry-run");
    let marker = env.root.join("called.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "\"M02-followup\"", 50);
    let agy = standard_fake_agy(&env, &marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("DRY RUN"));
    assert!(stdout.contains("max_model_calls=4"));
    assert!(!marker.exists(), "dry run must never invoke fake CLIs");
    assert!(!env.state.exists(), "dry run must not create state_dir");
}

#[test]
fn successful_round_trip() {
    let env = TestEnv::new("round-trip");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "\"M02-followup\"", 50);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "accepted");
    assert_eq!(cp["milestone_id"], "M01-greeting");
    assert_eq!(cp["recommended_next_milestone_id"], "M02-followup");
    assert_eq!(cp["telemetry"]["codex_plan_calls"], 1);
    assert_eq!(cp["telemetry"]["agy_impl_calls"], 1);
    assert_eq!(cp["telemetry"]["codex_review_calls"], 1);
    assert_eq!(cp["telemetry"]["total_model_calls"], 3);
    // 60 (plan) + 25 (agy) + 60 (review) = 145
    assert_eq!(cp["telemetry"]["reported_total_tokens"], 145);

    // Ensure raw last-message files were removed after reading.
    let leftover_last: Vec<_> = fs::read_dir(&env.state)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".last.json"))
        .collect();
    assert!(leftover_last.is_empty(), "raw .last.json must not persist");
}

#[test]
fn failed_tests_rejected_despite_text_claim() {
    let env = TestEnv::new("failed-tests");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "wrong content");
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(7));
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "check_failed");
    assert_eq!(cp["checks"][0]["passed"], false);
    assert_eq!(cp["telemetry"]["codex_review_calls"], 0);
}

#[test]
fn invalid_model_output_stops_cleanly() {
    let env = TestEnv::new("invalid-output");
    let agy_marker = env.root.join("agy.marker");
    let codex = env.write_script(
        "bad-codex",
        r#"#!/usr/bin/env bash
cat >/dev/null
echo '{"type":"last_message","text":"not valid json at all"}'
"#,
    );
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(5));
    assert!(!agy_marker.exists(), "AGY must not run after invalid plan");
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "invalid_model_output");

    // Also test unapproved milestone_id in plan.
    let codex2 = env.write_script(
        "evil-plan-codex",
        r#"#!/usr/bin/env bash
cat >/dev/null
echo '{"type":"last_message","text":"{\"milestone_id\":\"M99-unapproved\",\"rationale\":\"inject\",\"focus_notes\":\"\"}"}'
"#,
    );
    let cfg2 = env.write_config(&codex2, &agy, "");
    let out2 = env.run_runner(&["--config", cfg2.to_str().unwrap(), "--execute"]);
    assert_eq!(out2.status.code(), Some(5));
    assert!(!agy_marker.exists());
}

#[test]
fn wrong_branch_and_dirty_worktree_stop_before_models() {
    let env = TestEnv::new("preflight");
    let marker = env.root.join("called.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    // Dirty worktree
    fs::write(env.repo.join("untracked.txt"), "user work\n").unwrap();
    let out_dirty = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out_dirty.status.code(), Some(3));
    assert!(!marker.exists());
    fs::remove_file(env.repo.join("untracked.txt")).unwrap();

    // Wrong branch
    run_git(&env.repo, &["checkout", "-b", "other-branch"]);
    let out_branch = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out_branch.status.code(), Some(3));
    assert!(!marker.exists());
}

#[test]
fn duplicate_run_lock_prevents_second_run() {
    let env = TestEnv::new("lock");
    let marker = env.root.join("called.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    fs::create_dir_all(&env.state).unwrap();
    let canonical = fs::canonicalize(&env.repo).unwrap();
    let mut hasher = DefaultHasher::new();
    canonical.hash(&mut hasher);
    let lock_path = env
        .state
        .join(format!("worktree-{:016x}.lock", hasher.finish()));
    fs::write(&lock_path, "pid=999999\n").unwrap();

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(4));
    assert!(!marker.exists());
    assert!(
        lock_path.exists(),
        "existing lock must not be deleted by blocked run"
    );
}

#[test]
fn timeout_kills_child_and_checkpoints() {
    let env = TestEnv::new("timeout");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "slow-agy",
        r#"#!/usr/bin/env bash
sleep 15
"#,
    );
    let cfg_path = env.root.join("timeout.toml");
    let content = format!(
        r#"worktree_path = "{repo}"
expected_branch = "main"
state_dir = "{state}"
[budgets]
command_timeout_secs = 1
wall_clock_timeout_secs = 10
max_model_calls = 4
[codex]
bin = "{codex}"
[agy]
bin = "{agy}"
[[milestones]]
id = "M01-greeting"
title = "Slow"
goal = "Timeout test"
instructions = "Sleep"
allowed_paths = ["notes/"]
[[milestones.checks]]
name = "noop"
program = "true"
"#,
        repo = env.repo.display(),
        state = env.state.display(),
        codex = codex.display(),
        agy = agy.display(),
    );
    fs::write(&cfg_path, content).unwrap();

    let out = env.run_runner(&["--config", cfg_path.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(124));
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "timed_out");
}

#[test]
fn permission_failure_stops_without_bypass() {
    let env = TestEnv::new("perm");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "perm-agy",
        r#"#!/usr/bin/env bash
echo "Error: permission denied writing notes/greeting.txt" >&2
exit 1
"#,
    );
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(8));
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "permission_denied");
    assert_eq!(cp["telemetry"]["agy_impl_calls"], 1);
    assert_eq!(cp["telemetry"]["agy_correction_calls"], 0);
}

#[test]
fn call_and_token_budget_exhaustion() {
    // Call budget exhaustion
    let env1 = TestEnv::new("call-budget");
    let marker1 = env1.root.join("m1.marker");
    let codex1 = standard_fake_codex(&env1, &marker1, "ACCEPT", "null", 10);
    let agy1 = standard_fake_agy(&env1, &marker1, "hello world");
    let cfg1 = env1.root.join("b1.toml");
    fs::write(
        &cfg1,
        fs::read_to_string(env1.write_config(&codex1, &agy1, ""))
            .unwrap()
            .replace("max_model_calls = 4", "max_model_calls = 1"),
    )
    .unwrap();
    let out1 = env1.run_runner(&["--config", cfg1.to_str().unwrap(), "--execute"]);
    assert_eq!(out1.status.code(), Some(10));
    let (_, cp1) = env1.find_checkpoint();
    assert_eq!(cp1["status"], "budget_exhausted");
    assert_eq!(cp1["telemetry"]["total_model_calls"], 1);

    // Token budget exhaustion
    let env2 = TestEnv::new("token-budget");
    let marker2 = env2.root.join("m2.marker");
    let codex2 = standard_fake_codex(&env2, &marker2, "ACCEPT", "null", 150);
    let agy2 = standard_fake_agy(&env2, &marker2, "hello world");
    let cfg2 = env2.write_config(&codex2, &agy2, "max_reported_tokens = 100");
    let out2 = env2.run_runner(&["--config", cfg2.to_str().unwrap(), "--execute"]);
    assert_eq!(out2.status.code(), Some(10));
    let (_, cp2) = env2.find_checkpoint();
    assert_eq!(cp2["status"], "budget_exhausted");
    assert_eq!(cp2["telemetry"]["reported_total_tokens"], 160);
}

#[test]
fn revise_single_correction_stops_for_review() {
    let env = TestEnv::new("revise");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "REVISE", "null", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(12));
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "stopped_for_review");
    assert_eq!(cp["telemetry"]["agy_impl_calls"], 1);
    assert_eq!(cp["telemetry"]["agy_correction_calls"], 1);
    assert_eq!(cp["telemetry"]["codex_review_calls"], 1);
    assert_eq!(cp["telemetry"]["total_model_calls"], 4);
}

#[test]
fn no_codex_mode_stops_at_review_and_explicit_resume_finishes() {
    let env = TestEnv::new("no-codex-resume");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");
    let plan = env.root.join("plan.json");
    fs::write(
        &plan,
        r#"{"milestone_id":"M01-greeting","rationale":"saved plan","focus_notes":""}"#,
    )
    .unwrap();

    let out1 = env.run_runner(&[
        "--config",
        cfg.to_str().unwrap(),
        "--plan-file",
        plan.to_str().unwrap(),
        "--no-codex",
        "--execute",
    ]);
    assert!(
        out1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        !codex_marker.exists(),
        "--no-codex must make zero Codex calls"
    );
    let (cp_path, cp1) = env.find_checkpoint();
    assert_eq!(cp1["status"], "awaiting_review");
    assert_eq!(cp1["telemetry"]["codex_plan_calls"], 0);
    assert_eq!(cp1["telemetry"]["codex_review_calls"], 0);

    // Explicit resume completes the review step without re-running AGY.
    let out2 = env.run_runner(&[
        "--config",
        cfg.to_str().unwrap(),
        "--resume",
        cp_path.to_str().unwrap(),
        "--execute",
    ]);
    assert!(
        out2.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(codex_marker.exists(), "resume should run Codex review");
    let agy_calls = fs::read_to_string(&agy_marker).unwrap().lines().count();
    assert_eq!(
        agy_calls, 1,
        "resume from awaiting_review must not re-run AGY"
    );
}

#[test]
fn out_of_scope_change_rejected() {
    let env = TestEnv::new("scope");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "scope-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "hello world" > notes/greeting.txt
echo "oops" > outside.txt
echo '{"milestone_id":"M01-greeting","status":"done","summary":"done","claimed_files":["notes/greeting.txt"],"blocker":null}'
"#,
    );
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert_eq!(out.status.code(), Some(6));
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "out_of_scope_change");
}

#[test]
fn secret_redaction_in_output_and_logs() {
    let env = TestEnv::new("redact");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "secret-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "hello world" > notes/greeting.txt
echo '{"milestone_id":"M01-greeting","status":"done","summary":"leaked sk-1234567890abcdefghijklmnop Bearer mysecretjwtvalue","claimed_files":["notes/greeting.txt"],"blocker":null}'
"#,
    );
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let log = env.find_log_content();
    assert!(!stdout.contains("sk-1234567890abcdefghijklmnop"));
    assert!(!stdout.contains("mysecretjwtvalue"));
    assert!(!log.contains("sk-1234567890abcdefghijklmnop"));
    assert!(!log.contains("mysecretjwtvalue"));
}

#[test]
fn plan_dry_run_makes_no_model_calls() {
    let env = TestEnv::new("plan-dry-run");
    let marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "null", 10);

    let out = env.run_runner(&[
        "plan",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--codex-bin",
        codex.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("PLAN DRY RUN"));
    assert!(!marker.exists(), "plan dry-run must never invoke Codex");
}

#[test]
fn interactive_plan_asks_then_saves_approved_roadmap() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("interactive-plan");
    let roadmap_out = env.state.join("roadmap.toml");
    let codex = env.write_script(
        "interactive-codex",
        r#"#!/usr/bin/env bash
set -euo pipefail
prompt="$(cat)"
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if echo "$prompt" | grep -q "Owner: Keep it small"; then
  payload='{"status":"roadmap","question":null,"summary":"Two synthetic milestones","milestones":[{"id":"M01-a","title":"First note","goal":"Write notes/a.txt","instructions":"Write alpha to notes/a.txt","allowed_paths":["notes/"],"subagent_hint":"Read notes/README.md first","checks":[{"name":"check-a","program":"grep","args":["-Fxq","alpha","notes/a.txt"]}]},{"id":"M02-b","title":"Second note","goal":"Write notes/b.txt","instructions":"Write beta to notes/b.txt","allowed_paths":["notes/"],"subagent_hint":null,"checks":[{"name":"check-b","program":"grep","args":["-Fxq","beta","notes/b.txt"]}]}]}'
else
  payload='{"status":"ask","question":"Keep scope minimal?","summary":"Clarifying","milestones":[]}'
fi
printf '%s' "$payload" > "$out_file"
echo '{"type":"turn.completed","usage":{"input_tokens":30,"output_tokens":10,"total_tokens":40}}'
"#,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "plan",
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--out",
            roadmap_out.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--goal",
            "Create two note files",
            "--execute",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"Keep it small\nAPPROVE\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(roadmap_out.exists(), "approved roadmap must be saved");
    let saved = fs::read_to_string(&roadmap_out).unwrap();
    assert!(saved.contains("M01-a"));
    assert!(saved.contains("M02-b"));
    assert!(saved.contains("subagent_hint"));
}

#[test]
fn multi_milestone_run_with_commit_accepted_advances_cleanly() {
    let env = TestEnv::new("multi-milestone-commit");
    let codex = env.write_script(
        "multi-codex",
        r#"#!/usr/bin/env bash
set -euo pipefail
prompt="$(cat)"
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if echo "$prompt" | grep -q "Select exactly ONE milestone"; then
  payload='{"milestone_id":"M01-greeting","rationale":"start M01","focus_notes":""}'
elif echo "$prompt" | grep -q "Milestone ID: M01-greeting"; then
  payload='{"decision":"ACCEPT","milestone_id":"M01-greeting","summary":"M01 accepted","revision_instructions":null,"next_milestone_id":"M02-followup"}'
else
  payload='{"decision":"ACCEPT","milestone_id":"M02-followup","summary":"M02 accepted","revision_instructions":null,"next_milestone_id":null}'
fi
printf '%s' "$payload" > "$out_file"
echo '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}'
"#,
    );
    let agy = env.write_script(
        "multi-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
prompt="$2"
if echo "$prompt" | grep -q "Milestone ID: M01-greeting"; then
  echo "hello world" > notes/greeting.txt
  echo '{"structured_output":{"milestone_id":"M01-greeting","status":"done","summary":"created greeting","claimed_files":["notes/greeting.txt"],"blocker":null}}'
else
  echo "ok" > notes/followup.txt
  echo '{"structured_output":{"milestone_id":"M02-followup","status":"done","summary":"created followup","claimed_files":["notes/followup.txt"],"blocker":null}}'
fi
"#,
    );
    let cfg = env.write_config(&codex, &agy, "");
    let cfg_text = fs::read_to_string(&cfg)
        .unwrap()
        .replace("max_model_calls = 4", "max_model_calls = 8");
    fs::write(&cfg, cfg_text).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--max-milestones",
        "2",
        "--commit-accepted",
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "accepted");
    assert_eq!(
        cp["completed_milestones"],
        serde_json::json!(["M01-greeting", "M02-followup"])
    );
    assert_eq!(cp["local_commits"].as_array().unwrap().len(), 2);

    let log = Command::new("git")
        .args(["log", "--oneline", "-n", "3"])
        .current_dir(&env.repo)
        .output()
        .unwrap();
    let log_str = String::from_utf8_lossy(&log.stdout);
    assert!(log_str.contains("qtr(M01-greeting)"));
    assert!(log_str.contains("qtr(M02-followup)"));

    // Verify `status` subcommand renders cleanly.
    let status_out = env.run_runner(&[
        "status",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(status_out.status.success());
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_stdout.contains("QTR"));
    assert!(status_stdout.contains("ACCEPTED"));
    assert!(status_stdout.contains("M01-greeting"));
    assert!(status_stdout.contains("M02-followup"));
}

#[test]
fn init_works_from_any_repo_folder() {
    let env = TestEnv::new("init-any-folder");
    let roadmap_out = env.state.join("roadmap.toml");
    let out = env.run_runner(&[
        "init",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--out",
        roadmap_out.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(roadmap_out.exists());
    let content = fs::read_to_string(&roadmap_out).unwrap();
    assert!(content.contains("M01-starter"));
    assert!(content.contains("allow_local_commit = false"));
}

#[test]
fn multi_milestone_pauses_without_commit_accepted() {
    let env = TestEnv::new("multi-pause-no-commit");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "\"M02-followup\"", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");
    let cfg_text = fs::read_to_string(&cfg)
        .unwrap()
        .replace("max_model_calls = 4", "max_model_calls = 8");
    fs::write(&cfg, cfg_text).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--max-milestones",
        "2",
        "--execute",
        "--no-color",
    ]);
    assert!(out.status.success());
    let (_, cp) = env.find_checkpoint();
    assert_eq!(
        cp["completed_milestones"],
        serde_json::json!(["M01-greeting"])
    );
    assert_eq!(cp["local_commits"].as_array().unwrap().len(), 0);
    assert!(String::from_utf8_lossy(&out.stdout).contains("NEXT MILESTONE PAUSED"));
}

#[test]
fn limits_command_displays_agy_quota_and_codex_budget() {
    let env = TestEnv::new("limits");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "quota-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "usage" ]; then
  echo '{"used_percent":67.5,"remaining_percent":32.5,"reset_at":"in 2h 15m","label":"Gemini Helium"}'
  exit 0
fi
echo '{}'
"#,
    );
    let cfg = env.write_config(&codex, &agy, "max_reported_tokens = 1000");

    // Dry-run limits must NOT invoke agy usage.
    let dry = env.run_runner(&["limits", "--config", cfg.to_str().unwrap(), "--no-color"]);
    assert!(dry.status.success());
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_out.contains("CODEX"));
    assert!(dry_out.contains("AGY"));
    assert!(dry_out.contains("pass --execute"));

    // Live limits queries fake `agy usage --output-format json`.
    let live = env.run_runner(&[
        "limits",
        "--config",
        cfg.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(
        live.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&live.stderr)
    );
    let live_out = String::from_utf8_lossy(&live.stdout);
    assert!(live_out.contains("68%") || live_out.contains("67%"));
    assert!(live_out.contains("WARN"));
    assert!(live_out.contains("in 2h 15m"));
    assert!(live_out.contains("no standalone quota CLI"));
}

#[test]
fn interactive_shell_supports_slash_commands_and_limit() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("shell-slash");
    let marker = env.root.join("called.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "shell-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "usage" ]; then
  echo '{"used_percent":25.0,"remaining_percent":75.0,"reset_at":"in 4h"}'
  exit 0
fi
echo "hello world" > notes/greeting.txt
echo '{"structured_output":{"milestone_id":"M01-greeting","status":"done","summary":"done","claimed_files":["notes/greeting.txt"],"blocker":null}}'
"#,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"/help\n/help reset\n/reset\n/dry\n/limit\n/exec on\n/limit\n/commit on\n/quit\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("INTERACTIVE · LIVE"));
    assert!(stdout.contains("COMMAND GUIDE · /reset"));
    assert!(stdout.contains("saved repo memory is already empty"));
    assert!(stdout.contains("switched to DRY RUN"));
    assert!(stdout.contains("/limit"));
    assert!(stdout.contains("25%"));
    assert!(stdout.contains("in 4h"));
    assert!(stdout.contains("Goodbye."));
    assert!(
        !marker.exists(),
        "shell slash commands must not call Codex unexpectedly"
    );
}

#[test]
fn interactive_shell_live_default_model_and_config_persist() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("shell-config-persist");
    let marker = env.root.join("called.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "cfg-agy",
        "#!/usr/bin/env bash\nif [ \"${1:-}\" = \"--version\" ]; then echo '1.6.1'; exit 0; fi\necho '{\"used_percent\":10.0,\"remaining_percent\":90.0}'\n",
    );

    // Session 1: starts LIVE without --execute, customizes models & settings via slash commands.
    let mut child1 = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child1
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"/engine agy-solo\n/lead-model gemini-neon high\n/dev-model gemini-carbon low\n/rounds 4\n/commit on\n/qa-gate on\n/parallel on\n/fail-fast on\n/config\n/quit\n",
        )
        .unwrap();
    let out1 = child1.wait_with_output().unwrap();
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(
        out1.status.success(),
        "stdout: {stdout1}\nstderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(stdout1.contains("INTERACTIVE · LIVE"), "stdout: {stdout1}");
    assert!(stdout1.contains("QTR CONFIGURATION"), "stdout: {stdout1}");
    assert!(stdout1.contains("gemini-neon"), "stdout: {stdout1}");
    assert!(stdout1.contains("gemini-carbon"), "stdout: {stdout1}");

    // Verify preferences.toml was persisted.
    let prefs_raw = fs::read_to_string(env.state.join("preferences.toml")).unwrap();
    assert!(prefs_raw.contains("gemini-neon"), "prefs: {prefs_raw}");
    assert!(prefs_raw.contains("gemini-carbon"), "prefs: {prefs_raw}");
    assert!(
        prefs_raw.contains("default_rounds = 4"),
        "prefs: {prefs_raw}"
    );
    assert!(prefs_raw.contains("qa_gate = true"), "prefs: {prefs_raw}");

    // Session 2: --dry-run overrides live default while preserving all saved models & options.
    let mut child2 = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--agy-bin",
            agy.to_str().unwrap(),
            "--dry-run",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"/config\n/config reset\n/quit\n")
        .unwrap();
    let out2 = child2.wait_with_output().unwrap();
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        out2.status.success(),
        "stdout: {stdout2}\nstderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(stdout2.contains("INTERACTIVE · DRY"), "stdout: {stdout2}");
    assert!(stdout2.contains("agy-solo"), "stdout: {stdout2}");
    assert!(stdout2.contains("gemini-neon"), "stdout: {stdout2}");
    assert!(stdout2.contains("gemini-carbon"), "stdout: {stdout2}");
    assert!(!env.state.join("preferences.toml").exists());
}

#[test]
fn handoffs_appear_in_live_round_trip_output() {
    let env = TestEnv::new("handoffs");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("handing milestone M01-greeting"));
    assert!(stdout.contains("returning edits for scope + check verification"));
    assert!(stdout.contains("sending bounded evidence for M01-greeting"));
}

#[test]
fn shell_chat_spawns_parallel_agy_subagents_and_synthesizes() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("shell-chat-subagents");
    let codex = env.write_script(
        "chat-codex",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "codex-cli 0.179.0"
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
if echo "$prompt" | grep -q "Sub-agent responses"; then
  payload='{"action":"conclude","reply":"Final synthesis from both sub-agents: plan is ready and skills explained.","follow_ups":[]}'
elif echo "$prompt" | grep -q "Owner: start a discussion"; then
  payload='{"action":"discuss_with_agy","reply":"Starting read-only discussion with 2 AGY sub-agents.","rounds":2,"subagents":[{"name":"today-focus","role":"Planner","task":"Today plan"},{"name":"skills-guide","role":"Skills guide","task":"Explain skills"}],"summary_hint":null}'
else
  payload='{"action":"reply","reply":"Hello from Codex lead!","rounds":null,"subagents":[],"summary_hint":null}'
fi
printf '%s' "$payload" > "$out_file"
echo '{"type":"turn.completed","usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}'
"#,
    );
    let agy = env.write_script(
        "chat-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "1.6.1"
  exit 0
fi
prompt="$2"
if echo "$prompt" | grep -q "skills-guide"; then
  echo '{"result":"Skills are SKILL.md playbooks loaded on demand."}'
else
  echo '{"result":"Today focus: clarify goals then approve milestones."}'
fi
"#,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--agy-bin",
            agy.to_str().unwrap(),
            "--execute",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"hi\nstart a discussion with AGY sub-agents\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("codex: ✓ codex-cli 0.179.0"));
    assert!(stdout.contains("agy: ✓ 1.6.1"));
    assert!(stdout.contains("Hello from Codex lead!"));
    assert!(stdout.contains("[SA-1]"));
    assert!(stdout.contains("[SA-2]"));
    assert!(stdout.contains("today-focus"));
    assert!(stdout.contains("skills-guide"));
    assert!(stdout.contains("SKILL.md playbooks"));
    assert!(stdout.contains("Final synthesis from both sub-agents"));
}

#[test]
fn denied_bash_triggers_codex_approval_and_clean_retry() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("denied-approval-retry");
    let flag = env.root.join("retried.flag");
    let codex = env.write_script(
        "perm-codex",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "codex-cli 0.179.0"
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
if echo "$prompt" | grep -q "reviewing an AGY permission denial"; then
  payload='{"decision":"APPROVE_RETRY_NO_TOOLS","reason":"Discussion needs no Bash tool","revised_task":"Explain AGY skills in plain text without Bash."}'
elif echo "$prompt" | grep -q "Sub-agent responses"; then
  payload='{"action":"conclude","reply":"Both sub-agents answered after Codex approved no-tool retry!","follow_ups":[]}'
else
  payload='{"action":"discuss_with_agy","reply":"Starting discussion","rounds":1,"subagents":[{"name":"agy-skills","role":"Specialist","task":"Explain skills"}],"summary_hint":null}'
fi
printf '%s' "$payload" > "$out_file"
echo '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}'
"#,
    );
    let agy = env.write_script(
        "perm-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "1.6.1"
  exit 0
fi
if [ ! -f "{flag}" ]; then
  touch "{flag}"
  echo '{{"conversation_id":"a9de0add-cb6c-4e92-a04d-63528a02486b","status":"SUCCESS","response":"","duration_seconds":4.5,"num_turns":1,"usage":{{"input_tokens":19326,"output_tokens":279,"thinking_tokens":177,"cache_read_tokens":0,"total_tokens":19605}},"denied_actions":[{{"action":"command","display_name":"Bash"}}]}}'
else
  echo '{{"conversation_id":"a9de0add-cb6c-4e92-a04d-63528a02486b","status":"SUCCESS","response":"Skills are SKILL.md playbooks loaded when relevant.","duration_seconds":1.2,"num_turns":1,"usage":{{"input_tokens":500,"output_tokens":50,"thinking_tokens":20,"cache_read_tokens":0,"total_tokens":550}},"denied_actions":[]}}'
fi
"#,
            flag = flag.display()
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--agy-bin",
            agy.to_str().unwrap(),
            "--execute",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"start discussion\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("permission denied for: Bash"));
    assert!(stdout.contains("APPROVE_RETRY_NO_TOOLS"));
    assert!(stdout.contains("SKILL.md playbooks loaded when relevant"));
    assert!(stdout.contains("Both sub-agents answered after Codex approved no-tool retry"));
    assert!(!stdout.contains("\"conversation_id\""));
}

#[test]
fn multi_round_codex_agy_debate_uses_conversation_resume() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("multi-round-debate");
    let resume_log = env.root.join("resume.log");
    let codex = env.write_script(
        "debate-codex",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "codex-cli 0.179.0"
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
if echo "$prompt" | grep -q "round 1/3"; then
  payload='{"action":"follow_up","reply":"Good baseline; digging deeper on security drift and QA checks.","follow_ups":[{"index":1,"message":"Which RLS count drift needs direct DB proof?"},{"index":2,"message":"What exact acceptance checks prove persona isolation?"}]}'
elif echo "$prompt" | grep -q "round 2/3"; then
  payload='{"action":"conclude","reply":"2-round debate complete: verify live RLS first, then lock Station/Owner build flavor isolation.","follow_ups":[]}'
else
  payload='{"action":"discuss_with_agy","reply":"Starting 3-round deep debate.","rounds":3,"subagents":[{"name":"security","role":"Security reviewer","task":"Initial security review"},{"name":"qa","role":"QA lead","task":"Initial QA review"}],"summary_hint":null}'
fi
printf '%s' "$payload" > "$out_file"
echo '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}'
"#,
    );
    let agy = env.write_script(
        "debate-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "1.6.1"
  exit 0
fi
prompt="$2"
conv_arg=""
while [ $# -gt 0 ]; do
  case "$1" in
    --conversation) conv_arg="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "$conv_arg" ]; then
  echo "RESUMED:$conv_arg" >> "{resume_log}"
  echo '{{"conversation_id":"'"$conv_arg"'","status":"SUCCESS","response":"Follow-up answer verified in same thread.","usage":{{"total_tokens":100,"thinking_tokens":10}},"denied_actions":[]}}'
elif echo "$prompt" | grep -q "security"; then
  echo '{{"conversation_id":"conv-sec-1","status":"SUCCESS","response":"Round 1 security baseline.","usage":{{"total_tokens":100,"thinking_tokens":10}},"denied_actions":[]}}'
else
  echo '{{"conversation_id":"conv-qa-2","status":"SUCCESS","response":"Round 1 QA baseline.","usage":{{"total_tokens":100,"thinking_tokens":10}},"denied_actions":[]}}'
fi
"#,
            resume_log = resume_log.display()
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            codex.to_str().unwrap(),
            "--agy-bin",
            agy.to_str().unwrap(),
            "--execute",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"Run 3 round review with AGY sub-agents\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ROUND 1/3"));
    assert!(stdout.contains("ROUND 2/3"));
    assert!(stdout.contains("2 via --conversation resume"));
    assert!(stdout.contains("2-round debate complete"));

    let resumed = fs::read_to_string(&resume_log).unwrap();
    assert!(resumed.contains("RESUMED:conv-sec-1"));
    assert!(resumed.contains("RESUMED:conv-qa-2"));
}

#[test]
fn agy_settings_file_passed_without_bypassing_sandbox() {
    let env = TestEnv::new("agy-settings");
    let settings_path = env.state.join("agy-settings.json");
    fs::create_dir_all(&env.state).unwrap();
    fs::write(
        &settings_path,
        r#"{"permissions":{"allow":["read_file(*)"],"ask":[],"deny":[]}}"#,
    )
    .unwrap();

    let args_log = env.root.join("agy-args.log");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "settings-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" > "{args_log}"
echo "hello world" > notes/greeting.txt
echo '{{"structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"ok","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
"#,
            args_log = args_log.display()
        ),
    );
    let cfg = env.write_config(&codex, &agy, "");
    let updated = fs::read_to_string(&cfg).unwrap().replace(
        "disable_slash_commands = true",
        &format!(
            "disable_slash_commands = true\nsettings_file = \"{}\"",
            settings_path.display()
        ),
    );
    fs::write(&cfg, updated).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let logged = fs::read_to_string(&args_log).unwrap();
    assert!(logged.contains("--settings"));
    assert!(logged.contains(settings_path.to_str().unwrap()));
    assert!(logged.contains("--sandbox"));
    assert!(!logged.contains("--dangerously-skip-permissions"));
}

#[test]
fn check_cwd_runs_in_subdirectory_and_rejects_escape() {
    let env = TestEnv::new("check-cwd");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");

    let cfg = env.write_config(&codex, &agy, "");
    let updated = fs::read_to_string(&cfg).unwrap().replace(
        "args = [\"-Fxq\", \"hello world\", \"notes/greeting.txt\"]",
        "args = [\"-Fxq\", \"hello world\", \"greeting.txt\"]\ncwd = \"notes\"",
    );
    fs::write(&cfg, updated).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["checks"][0]["passed"], true);

    // Reject path traversal outside worktree.
    let bad_cfg = env.write_config(&codex, &agy, "");
    let bad_updated = fs::read_to_string(&bad_cfg).unwrap().replace(
        "args = [\"-Fxq\", \"hello world\", \"notes/greeting.txt\"]",
        "args = [\"-Fxq\", \"hello world\", \"greeting.txt\"]\ncwd = \"../outside\"",
    );
    fs::write(&bad_cfg, bad_updated).unwrap();
    let bad_out = env.run_runner(&["run", "--config", bad_cfg.to_str().unwrap(), "--no-color"]);
    assert_eq!(bad_out.status.code(), Some(2));
}

#[test]
fn milestone_flag_skips_codex_plan_and_rejects_unknown() {
    let env = TestEnv::new("milestone-flag");
    let codex_marker = env.root.join("codex.marker");
    let agy_marker = env.root.join("agy.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &agy_marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    // Unknown milestone must fail closed with config_error (exit 2).
    let bad = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M99-unknown",
        "--no-color",
    ]);
    assert_eq!(bad.status.code(), Some(2));

    // Known milestone skips Codex plan call and runs AGY + Codex review directly.
    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "accepted");
    assert_eq!(cp["telemetry"]["codex_plan_calls"], 0);
    assert_eq!(cp["telemetry"]["codex_review_calls"], 1);
    assert_eq!(cp["telemetry"]["agy_impl_calls"], 1);
}

#[test]
fn check_failure_triggers_single_bounded_correction_and_reports_agy_tokens() {
    let env = TestEnv::new("check-fix-retry");
    let codex_marker = env.root.join("codex.marker");
    let agy_count = env.root.join("agy.count");
    let agy_prompt_log = env.root.join("agy-fix-prompt.log");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);

    // Fake check emits many PASS lines then a FAIL tail so we verify tail preservation.
    let check_script = env.write_script(
        "noisy-check",
        r#"#!/usr/bin/env bash
for i in $(seq 1 40); do
  echo "PASS src/mod_${i}.spec.ts"
done
if grep -Fxq "hello world" notes/greeting.txt; then
  echo "Test Suites: 40 passed, 40 total"
  exit 0
fi
echo "FAIL src/greeting.spec.ts"
echo "  expected: hello world"
echo "Test Suites: 1 failed, 39 passed, 40 total"
exit 1
"#,
    );

    let agy = env.write_script(
        "fix-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
COUNT_FILE="{count}"
PROMPT_LOG="{prompt_log}"
n=0
if [ -f "$COUNT_FILE" ]; then n=$(cat "$COUNT_FILE"); fi
n=$((n + 1))
echo "$n" > "$COUNT_FILE"
if [ "$n" -eq 1 ]; then
  echo "wrong content" > notes/greeting.txt
  echo '{{"usage":{{"input_tokens":100,"output_tokens":20,"total_tokens":120}},"structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"initial attempt","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
else
  printf '%s' "${{2:-}}" > "$PROMPT_LOG"
  echo "hello world" > notes/greeting.txt
  echo '{{"usage":{{"input_tokens":80,"output_tokens":15,"total_tokens":95}},"structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"fixed greeting","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
fi
"#,
            count = agy_count.display(),
            prompt_log = agy_prompt_log.display(),
        ),
    );

    let cfg = env.write_config(&codex, &agy, "");
    let updated = fs::read_to_string(&cfg).unwrap().replace(
        "program = \"grep\"\nargs = [\"-Fxq\", \"hello world\", \"notes/greeting.txt\"]",
        &format!("program = \"{}\"\nargs = []", check_script.display()),
    );
    fs::write(&cfg, updated).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let prompt_sent = fs::read_to_string(&agy_prompt_log).unwrap();
    assert!(prompt_sent.contains("FAIL src/greeting.spec.ts"));
    assert!(prompt_sent.contains("Test Suites: 1 failed"));
    assert!(stdout.contains("CHECK-FIX"));
    assert!(stdout.contains("215 reported"));

    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "accepted");
    assert_eq!(cp["telemetry"]["agy_impl_calls"], 1);
    assert_eq!(cp["telemetry"]["agy_correction_calls"], 1);
    assert_eq!(cp["telemetry"]["agy_reported_tokens"], 215);
    assert_eq!(cp["telemetry"]["codex_review_calls"], 1);
}

#[test]
fn milestone_flag_does_not_jump_backwards_with_commit_accepted() {
    let env = TestEnv::new("milestone-no-backward");
    let codex = env.write_script(
        "forward-codex",
        r#"#!/usr/bin/env bash
set -euo pipefail
prompt="$(cat)"
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done
payload='{"decision":"ACCEPT","milestone_id":"M02-followup","summary":"M02 accepted","revision_instructions":null,"next_milestone_id":"M01-greeting"}'
printf '%s' "$payload" > "$out_file"
echo '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}'
"#,
    );
    let agy = env.write_script(
        "forward-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "ok" > notes/followup.txt
echo '{"structured_output":{"milestone_id":"M02-followup","status":"done","summary":"created followup","claimed_files":["notes/followup.txt"],"blocker":null}}'
"#,
    );
    let cfg = env.write_config(&codex, &agy, "");
    let cfg_text = fs::read_to_string(&cfg)
        .unwrap()
        .replace("max_model_calls = 4", "max_model_calls = 8");
    fs::write(&cfg, cfg_text).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M02-followup",
        "--max-milestones",
        "2",
        "--commit-accepted",
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, cp) = env.find_checkpoint();
    assert_eq!(cp["status"], "accepted");
    assert_eq!(
        cp["completed_milestones"],
        serde_json::json!(["M02-followup"])
    );
    assert_eq!(cp["local_commits"].as_array().unwrap().len(), 1);
    assert_eq!(cp["telemetry"]["codex_plan_calls"], 0);
}

#[test]
fn revise_check_failure_auto_fixes_with_conversation_resume_and_ledger() {
    let env = TestEnv::new("revise-checkfix-ledger");
    let codex_count = env.root.join("codex.count");
    let codex_review2_prompt = env.root.join("codex-review2.prompt");
    let agy_count = env.root.join("agy.count");
    let agy_args_log = env.root.join("agy-args.log");

    let codex = env.write_script(
        "ledger-codex",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
prompt="$(cat)"
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output-last-message) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done
COUNT_FILE="{codex_count}"
n=0
if [ -f "$COUNT_FILE" ]; then n=$(cat "$COUNT_FILE"); fi
n=$((n + 1))
echo "$n" > "$COUNT_FILE"
if [ "$n" -eq 1 ]; then
  payload='{{"decision":"REVISE","milestone_id":"M01-greeting","summary":"needs trailing newline guard","revision_instructions":"Ensure greeting stays exact hello world","next_milestone_id":null}}'
elif [ "$n" -eq 2 ]; then
  printf '%s' "$prompt" > "{review2_prompt}"
  payload='{{"decision":"REVISE","milestone_id":"M01-greeting","summary":"second check","revision_instructions":"Double check greeting","next_milestone_id":null}}'
else
  payload='{{"decision":"ACCEPT","milestone_id":"M01-greeting","summary":"prior revise verified","revision_instructions":null,"next_milestone_id":null}}'
fi
printf '%s' "$payload" > "$out_file"
echo '{{"type":"turn.completed","usage":{{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}}'
"#,
            codex_count = codex_count.display(),
            review2_prompt = codex_review2_prompt.display(),
        ),
    );

    let agy = env.write_script(
        "ledger-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
COUNT_FILE="{agy_count}"
printf '%s\n---\n' "$*" >> "{args_log}"
n=0
if [ -f "$COUNT_FILE" ]; then n=$(cat "$COUNT_FILE"); fi
n=$((n + 1))
echo "$n" > "$COUNT_FILE"
if [ "$n" -eq 1 ]; then
  echo "hello world" > notes/greeting.txt
  echo '{{"conversation_id":"conv-m01-42","structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"impl ok","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
elif [ "$n" -eq 2 ]; then
  echo "broken during revise" > notes/greeting.txt
  echo '{{"conversation_id":"conv-m01-42","structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"revise broke test","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
else
  echo "hello world" > notes/greeting.txt
  echo '{{"conversation_id":"conv-m01-42","structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"check-fix restored test","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
fi
"#,
            agy_count = agy_count.display(),
            args_log = agy_args_log.display(),
        ),
    );

    let cfg = env.write_config(&codex, &agy, "");
    let updated = fs::read_to_string(&cfg)
        .unwrap()
        .replace(
            "max_codex_reviews_per_milestone = 1",
            "max_codex_reviews_per_milestone = 3",
        )
        .replace("max_agy_corrections = 1", "max_agy_corrections = 4")
        .replace("max_model_calls = 4", "max_model_calls = 12");
    fs::write(&cfg, updated).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let args_logged = fs::read_to_string(&agy_args_log).unwrap();
    assert!(
        args_logged.contains("--conversation conv-m01-42"),
        "expected AGY correction/check-fix to resume conversation_id: {args_logged}"
    );
    let review2 = fs::read_to_string(&codex_review2_prompt).unwrap();
    assert!(review2.contains("Prior REVISE request(s)"));
    assert!(review2.contains("Follow-up review rule:"));
    assert!(review2.contains("Ensure greeting stays exact hello world"));

    let ledger_path = env.state.join("ledger.json");
    assert!(ledger_path.exists(), "ledger.json must be persisted");
    let ledger: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&ledger_path).unwrap()).unwrap();
    assert_eq!(ledger["completed"][0]["milestone_id"], "M01-greeting");
}

#[test]
fn resume_from_correction_checks_failed_fixes_and_accepts() {
    let env = TestEnv::new("resume-check-failed");
    let agy_count = env.root.join("agy.count");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);

    let agy = env.write_script(
        "resume-fix-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
COUNT_FILE="{agy_count}"
n=0
if [ -f "$COUNT_FILE" ]; then n=$(cat "$COUNT_FILE"); fi
n=$((n + 1))
echo "$n" > "$COUNT_FILE"
if [ "$n" -eq 1 ]; then
  echo "bad" > notes/greeting.txt
  echo '{{"conversation_id":"conv-res-1","structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"bad first","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
else
  echo "hello world" > notes/greeting.txt
  echo '{{"conversation_id":"conv-res-1","structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"fixed on resume","claimed_files":["notes/greeting.txt"],"blocker":null}}}}'
fi
"#,
            agy_count = agy_count.display(),
        ),
    );

    // Run 1 with max_agy_corrections = 0 -> stops at checks_failed with edits on disk.
    let cfg = env.write_config(&codex, &agy, "");
    let cfg1 = fs::read_to_string(&cfg)
        .unwrap()
        .replace("max_agy_corrections = 1", "max_agy_corrections = 0");
    fs::write(&cfg, cfg1).unwrap();

    let first = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--execute",
        "--no-color",
    ]);
    assert_eq!(first.status.code(), Some(7));
    let (cp_path, cp1) = env.find_checkpoint();
    assert_eq!(cp1["phase"], "checks_failed");

    // Bump max_agy_corrections = 2 and resume -> fixes existing edits and accepts!
    let cfg2 = fs::read_to_string(&cfg)
        .unwrap()
        .replace("max_agy_corrections = 0", "max_agy_corrections = 2")
        .replace("max_model_calls = 4", "max_model_calls = 8");
    fs::write(&cfg, cfg2).unwrap();

    let resumed = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--resume",
        cp_path.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(
        resumed.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&resumed.stdout),
        String::from_utf8_lossy(&resumed.stderr)
    );
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(stdout.contains("RESUME CHECK-FIX"));
    assert!(stdout.contains("ACCEPTED"));
}

#[test]
fn agy_solo_full_round_trip_without_codex_binary() {
    let env = TestEnv::new("agy-solo-roundtrip");
    let args_log = env.root.join("agy-args.log");

    let agy = env.write_script(
        "solo-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "1.6.1 (test)"
  exit 0
fi
if [ "${{1:-}}" = "usage" ]; then
  echo '{{"used_percent":10.0,"remaining_percent":90.0,"reset_at":"in 4h"}}'
  exit 0
fi
printf 'ARGS:%s\n---\n' "$*" >> "{args_log}"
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
if [ -z "$prompt" ] && [ "${{1:-}}" = "-p" ]; then
  prompt="${{2:-}}"
fi

if [ "$mode" = "plan" ]; then
  if [ "$conv" = "dev-conv-99" ]; then
    echo "ERROR: dev conversation leaked to Lead!" >&2
    exit 99
  fi
  if echo "$prompt" | grep -q "read-only technical lead reviewing bounded evidence"; then
    cat <<'JSON'
{{"conversation_id":"lead-rev-1","status":"SUCCESS","response":"```json\n{{\"decision\":\"ACCEPT\",\"milestone_id\":\"M01-greeting\",\"summary\":\"solo lead verified\",\"revision_instructions\":null,\"next_milestone_id\":null}}\n```","usage":{{"input_tokens":20,"output_tokens":10,"total_tokens":30}},"denied_actions":[]}}
JSON
  else
    cat <<'JSON'
{{"conversation_id":"lead-plan-1","status":"SUCCESS","response":"```json\n{{\"milestone_id\":\"M01-greeting\",\"rationale\":\"start with M01\"}}\n```","usage":{{"input_tokens":18,"output_tokens":9,"total_tokens":27}},"denied_actions":[]}}
JSON
  fi
else
  echo "hello world" > notes/greeting.txt
  cat <<'JSON'
{{"conversation_id":"dev-conv-99","status":"SUCCESS","structured_output":{{"milestone_id":"M01-greeting","status":"done","summary":"created greeting","claimed_files":["notes/greeting.txt"],"blocker":null}},"usage":{{"input_tokens":25,"output_tokens":15,"total_tokens":40}},"denied_actions":[]}}
JSON
fi
"#,
            args_log = args_log.display(),
        ),
    );

    let cfg = env.write_config(Path::new("/nonexistent/codex"), &agy, "");
    let updated = format!(
        "{}\n[engine]\nmode = \"agy-solo\"\n",
        fs::read_to_string(&cfg).unwrap()
    );
    fs::write(&cfg, updated).unwrap();

    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--engine",
        "agy-solo",
        "--commit-accepted",
        "--execute",
        "--no-color",
    ]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ACCEPTED"), "stdout: {stdout}");

    let (_cp_path, cp) = env.find_checkpoint();
    assert_eq!(cp["phase"], "accepted");
    assert_eq!(cp["engine_mode"], "agy-solo");
    assert!(
        cp["local_commits"][0]["sha"].is_string(),
        "expected local_commits[0].sha in checkpoint: {cp}"
    );

    let log = fs::read_to_string(&args_log).unwrap();
    let plan_calls: Vec<&str> = log
        .split("---\n")
        .filter(|entry| entry.contains("--mode plan"))
        .collect();
    assert!(
        plan_calls.len() >= 2,
        "expected >=2 Lead plan/review calls, got: {log}"
    );
    for call in &plan_calls {
        assert!(
            call.contains("--sandbox"),
            "Lead call missing --sandbox: {call}"
        );
        assert!(
            !call.contains("dev-conv-99"),
            "Dev conversation ID leaked to Lead call: {call}"
        );
    }
}

#[test]
fn agy_solo_multi_round_looping_debate() {
    let env = TestEnv::new("agy-solo-debate");
    let prompts_log = env.root.join("debate-prompts.log");

    let agy = env.write_script(
        "solo-debate-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "1.6.1 (test)"
  exit 0
fi
if [ "${{1:-}}" = "usage" ]; then
  echo '{{"used_percent":12.0,"remaining_percent":88.0,"reset_at":"in 4h"}}'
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
printf 'CONV=%s | PROMPT=%s\n===\n' "$conv" "$prompt" >> "{prompts_log}"

if echo "$prompt" | grep -q "debate review\|reviewing AGY sub-agent outputs"; then
  if echo "$prompt" | grep -q "(round 1/3)"; then
    cat <<'JSON'
{{"conversation_id":"lead-d1","status":"SUCCESS","response":"```json\n{{\"action\":\"follow_up\",\"reply\":\"Round 1 reviewed; probing auth and secrets further.\",\"follow_ups\":[{{\"index\":1,\"message\":\"Round 2 follow-up: check token revocation paths.\"}},{{\"index\":2,\"message\":\"Round 2 follow-up: check log redaction rules.\"}}]}}\n```","usage":{{"total_tokens":50}},"denied_actions":[]}}
JSON
  elif echo "$prompt" | grep -q "(round 2/3)"; then
    cat <<'JSON'
{{"conversation_id":"lead-d2","status":"SUCCESS","response":"```json\n{{\"action\":\"follow_up\",\"reply\":\"Round 2 reviewed; requesting final check on negative tests.\",\"follow_ups\":[{{\"index\":1,\"message\":\"Round 3 follow-up: list exact negative auth test cases.\"}}]}}\n```","usage":{{"total_tokens":55}},"denied_actions":[]}}
JSON
  else
    cat <<'JSON'
{{"conversation_id":"lead-d3","status":"SUCCESS","response":"```json\n{{\"action\":\"conclude\",\"reply\":\"3-round AGY-Solo security debate complete! Verified gaps and negative tests ordered.\",\"follow_ups\":[]}}\n```","usage":{{"total_tokens":60}},"denied_actions":[]}}
JSON
  fi
elif [ -n "$conv" ]; then
  cat <<JSON
{{"conversation_id":"$conv","status":"SUCCESS","response":"Follow-up answer on $conv: verified scope and concrete test steps.","usage":{{"total_tokens":35}},"denied_actions":[]}}
JSON
elif echo "$prompt" | grep -q "Your name: auth-rls"; then
  echo '{{"conversation_id":"sa-conv-1","status":"SUCCESS","response":"Initial auth-rls analysis.","usage":{{"total_tokens":30}},"denied_actions":[]}}'
elif echo "$prompt" | grep -q "Your name: input-secrets"; then
  echo '{{"conversation_id":"sa-conv-2","status":"SUCCESS","response":"Initial input-secrets analysis.","usage":{{"total_tokens":30}},"denied_actions":[]}}'
else
  echo '{{"conversation_id":"sa-conv-3","status":"SUCCESS","response":"Initial negative-qa analysis.","usage":{{"total_tokens":30}},"denied_actions":[]}}'
fi
"#,
            prompts_log = prompts_log.display(),
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--execute",
            "--no-color",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    use std::io::Write;
    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin
            .write_all(
                b"/skills\n/skill security-audit\n/discuss 3 audit tenant auth boundaries\n/quit\n",
            )
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("security-audit"), "stdout: {stdout}");
    assert!(stdout.contains("ROUND 1/3"), "stdout: {stdout}");
    assert!(stdout.contains("ROUND 2/3"), "stdout: {stdout}");
    assert!(stdout.contains("ROUND 3/3"), "stdout: {stdout}");
    assert!(stdout.contains("FINAL SUMMARY"), "stdout: {stdout}");
    assert!(
        stdout.contains("3-round AGY-Solo security debate complete!"),
        "stdout: {stdout}"
    );

    let log = fs::read_to_string(&prompts_log).unwrap();
    assert!(
        log.contains("Assigned Skill Pack: security-audit"),
        "expected security-audit skill injected in sub-agent prompts: {log}"
    );
    assert!(
        log.contains("CONV=sa-conv-1") && log.contains("CONV=sa-conv-2"),
        "expected follow-up rounds to resume sub-agent conversation IDs: {log}"
    );
}

#[test]
fn agy_lead_rejects_non_plan_mode_and_disabled_sandbox() {
    let env = TestEnv::new("agy-lead-guards");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script("noop-agy", "#!/usr/bin/env bash\necho '{}'\n");

    let cfg_mode = env.write_config(&codex, &agy, "");
    let bad_mode = format!(
        "{}\n[agy_lead]\nmode = \"auto\"\nsandbox = true\n",
        fs::read_to_string(&cfg_mode).unwrap()
    );
    fs::write(&cfg_mode, bad_mode).unwrap();
    let out_mode = env.run_runner(&["run", "--config", cfg_mode.to_str().unwrap(), "--no-color"]);
    assert_eq!(
        out_mode.status.code(),
        Some(2),
        "expected ConfigError exit 2 for agy_lead.mode=auto, stderr: {}",
        String::from_utf8_lossy(&out_mode.stderr)
    );

    let cfg_sb = env.root.join("config-sb.toml");
    let bad_sb = format!(
        "{}\n[agy_lead]\nmode = \"plan\"\nsandbox = false\n",
        fs::read_to_string(env.write_config(&codex, &agy, "")).unwrap()
    );
    fs::write(&cfg_sb, bad_sb).unwrap();
    let out_sb = env.run_runner(&["run", "--config", cfg_sb.to_str().unwrap(), "--no-color"]);
    assert_eq!(
        out_sb.status.code(),
        Some(2),
        "expected ConfigError exit 2 for agy_lead.sandbox=false, stderr: {}",
        String::from_utf8_lossy(&out_sb.stderr)
    );
}

#[test]
fn doctor_and_init_detect_multi_stack_cwd() {
    let env = TestEnv::new("doctor-multi-stack");
    fs::write(
        env.repo.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        env.repo.join("package.json"),
        "{\"name\":\"demo\",\"workspaces\":[\"apps/*\"]}\n",
    )
    .unwrap();
    fs::create_dir_all(env.repo.join("apps/mobile")).unwrap();
    fs::write(
        env.repo.join("apps/mobile/pubspec.yaml"),
        "name: demo_mobile\n",
    )
    .unwrap();
    run_git(&env.repo, &["add", "."]);
    run_git(&env.repo, &["commit", "-m", "add multi-stack markers"]);

    let agy = env.write_script(
        "doc-agy",
        "#!/usr/bin/env bash\nif [ \"${1:-}\" = \"--version\" ]; then echo '1.6.1'; exit 0; fi\necho '{\"used_percent\":5.0,\"remaining_percent\":95.0}'\n",
    );

    let cfg = env.root.join("init-roadmap.toml");
    let init_out = env.run_runner(&[
        "init",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--out",
        cfg.to_str().unwrap(),
        "--engine",
        "agy-solo",
        "--no-color",
    ]);
    assert!(
        init_out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&init_out.stdout),
        String::from_utf8_lossy(&init_out.stderr)
    );
    let generated = fs::read_to_string(&cfg).unwrap();
    assert!(
        generated.contains("mode = \"agy-solo\""),
        "generated: {generated}"
    );
    assert!(
        generated.contains("cwd = \"apps/mobile\""),
        "generated: {generated}"
    );

    let doc_out = env.run_runner(&[
        "doctor",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--engine",
        "agy-solo",
        "--codex-bin",
        "/nonexistent/codex",
        "--agy-bin",
        agy.to_str().unwrap(),
        "--no-color",
    ]);
    let doc_stdout = String::from_utf8_lossy(&doc_out.stdout);
    let doc_stderr = String::from_utf8_lossy(&doc_out.stderr);
    assert!(
        doc_out.status.success(),
        "stdout: {doc_stdout}\nstderr: {doc_stderr}"
    );
    assert!(
        doc_stdout.contains("6 validated skill pack(s) ready"),
        "stdout: {doc_stdout}"
    );
    assert!(
        doc_stdout.to_lowercase().contains("flutter"),
        "stdout: {doc_stdout}"
    );
}

#[test]
fn qa_gate_and_parallel_checks_with_fail_fast() {
    // Part A: fail-fast parallel check cancels slow sibling promptly.
    let env_ff = TestEnv::new("parallel-fail-fast");
    let codex_marker = env_ff.root.join("codex.marker");
    let codex = standard_fake_codex(&env_ff, &codex_marker, "ACCEPT", "null", 10);
    let agy = env_ff.write_script(
        "ff-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "hello world" > notes/greeting.txt
echo '{"conversation_id":"ff-1","structured_output":{"milestone_id":"M01-greeting","status":"done","summary":"done","claimed_files":["notes/greeting.txt"],"blocker":null}}'
"#,
    );
    let cfg_ff = env_ff.write_config(&codex, &agy, "");
    let updated_ff = fs::read_to_string(&cfg_ff)
        .unwrap()
        .replace("max_agy_corrections = 1", "max_agy_corrections = 0")
        .replace(
            r#"[[milestones.checks]]
name = "check-greeting"
program = "grep"
args = ["-Fxq", "hello world", "notes/greeting.txt"]"#,
            r#"[[milestones.checks]]
name = "fast-fail"
program = "sh"
args = ["-c", "exit 1"]
parallel_group = "fast"
read_only = true

[[milestones.checks]]
name = "slow-sibling"
program = "sleep"
args = ["5"]
parallel_group = "fast"
read_only = true"#,
        );
    fs::write(&cfg_ff, updated_ff).unwrap();

    let start = std::time::Instant::now();
    let out_ff = env_ff.run_runner(&[
        "run",
        "--config",
        cfg_ff.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--parallel-checks",
        "--fail-fast",
        "--execute",
        "--no-color",
    ]);
    let elapsed = start.elapsed();
    assert_eq!(out_ff.status.code(), Some(7));
    assert!(
        elapsed.as_secs_f64() < 4.0,
        "expected fail-fast to cancel 5s sibling check quickly, took {:.2}s",
        elapsed.as_secs_f64()
    );

    // Part B: --qa-gate executes isolated read-only AGY QA reviewer and persists last_qa_notes.
    let env_qa = TestEnv::new("qa-gate");
    let codex_marker2 = env_qa.root.join("codex2.marker");
    let codex2 = standard_fake_codex(&env_qa, &codex_marker2, "ACCEPT", "null", 10);
    let agy_qa = env_qa.write_script(
        "qa-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
mode=""
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --mode) mode="$arg" ;;
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done
if [ "$mode" = "plan" ] && echo "$prompt" | grep -q "QA Gate reviewer"; then
  echo '{"conversation_id":"qa-iso-1","status":"SUCCESS","response":"{\"verdict\":\"PASS\",\"summary\":\"All checks clean, no races found\",\"findings\":[\"Verified single file diff\"]}","usage":{"total_tokens":20},"denied_actions":[]}'
else
  echo "hello world" > notes/greeting.txt
  echo '{"conversation_id":"dev-qa-1","structured_output":{"milestone_id":"M01-greeting","status":"done","summary":"impl ok","claimed_files":["notes/greeting.txt"],"blocker":null}}'
fi
"#,
    );
    let cfg_qa = env_qa.write_config(&codex2, &agy_qa, "");
    let out_qa = env_qa.run_runner(&[
        "run",
        "--config",
        cfg_qa.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--qa-gate",
        "--execute",
        "--no-color",
    ]);
    assert!(
        out_qa.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_qa.stdout),
        String::from_utf8_lossy(&out_qa.stderr)
    );
    let stdout_qa = String::from_utf8_lossy(&out_qa.stdout);
    assert!(stdout_qa.contains("QA GATE"), "stdout: {stdout_qa}");
    let (_cp_path, cp) = env_qa.find_checkpoint();
    assert!(
        cp["last_qa_notes"]
            .as_str()
            .unwrap_or("")
            .contains("All checks clean"),
        "expected last_qa_notes in checkpoint: {cp}"
    );
}

#[test]
fn quota_watchdog_pauses_cleanly_with_exit_13() {
    let env = TestEnv::new("quota-watchdog");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy_marker = env.root.join("agy-called.marker");
    let agy = env.write_script(
        "low-quota-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "usage" ]; then
  echo '{{"used_percent":88.0,"remaining_percent":12.0,"reset_at":"in 2h"}}'
  exit 0
fi
touch "{agy_marker}"
echo '{{}}'
"#,
            agy_marker = agy_marker.display(),
        ),
    );
    let cfg = env.write_config(&codex, &agy, "min_remaining_quota_pct = 25.0");
    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--show-quota",
        "--execute",
        "--no-color",
    ]);
    assert_eq!(
        out.status.code(),
        Some(13),
        "expected exit 13 (quota_low), got {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !codex_marker.exists(),
        "Codex must not be called when quota low"
    );
    assert!(
        !agy_marker.exists(),
        "AGY must not be called when quota low"
    );
}

#[test]
fn report_diff_and_safe_rollback_preserve_untracked() {
    let env = TestEnv::new("report-diff-rollback");
    let codex_marker = env.root.join("codex.marker");
    let codex = standard_fake_codex(&env, &codex_marker, "ACCEPT", "null", 10);
    let agy = env.write_script(
        "rb-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "hello world" > notes/greeting.txt
echo '{"conversation_id":"rb-1","structured_output":{"milestone_id":"M01-greeting","status":"done","summary":"added greeting","claimed_files":["notes/greeting.txt"],"blocker":null}}'
"#,
    );
    let cfg = env.write_config(&codex, &agy, "");
    let run_out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--milestone",
        "M01-greeting",
        "--commit-accepted",
        "--execute",
        "--no-color",
    ]);
    assert!(run_out.status.success());

    let head_before = String::from_utf8(
        Command::new("git")
            .args(["-C", env.repo.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();

    fs::write(env.repo.join("my-scratch-notes.txt"), "keep me safe\n").unwrap();

    let report_path = env.root.join("QTR-REPORT.md");
    let report_out = env.run_runner(&[
        "report",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--out",
        report_path.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(report_out.status.success());
    let report_md = fs::read_to_string(&report_path).unwrap();
    assert!(report_md.contains("M01-greeting"), "report: {report_md}");

    let diff_out = env.run_runner(&[
        "diff",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--ref",
        "HEAD~1",
        "--no-color",
    ]);
    assert!(diff_out.status.success());
    let diff_stdout = String::from_utf8_lossy(&diff_out.stdout);
    assert!(
        diff_stdout.contains("notes/greeting.txt"),
        "diff stdout: {diff_stdout}"
    );

    // Dry-run rollback must NOT alter HEAD.
    let rb_dry = env.run_runner(&[
        "rollback",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--ref",
        "HEAD~1",
        "--no-color",
    ]);
    assert!(rb_dry.status.success());
    let head_after_dry = String::from_utf8(
        Command::new("git")
            .args(["-C", env.repo.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(head_before, head_after_dry);

    // Execute rollback: creates qtr-backup/* branch, reverts commit, keeps untracked file.
    let rb_exec = env.run_runner(&[
        "rollback",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--ref",
        "HEAD~1",
        "--execute",
        "--no-color",
    ]);
    assert!(
        rb_exec.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rb_exec.stdout),
        String::from_utf8_lossy(&rb_exec.stderr)
    );
    let branches = String::from_utf8(
        Command::new("git")
            .args([
                "-C",
                env.repo.to_str().unwrap(),
                "branch",
                "--list",
                "qtr-backup/*",
            ])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        branches.contains("qtr-backup/"),
        "expected qtr-backup branch, got: {branches}"
    );
    assert!(!env.repo.join("notes/greeting.txt").exists());
    assert_eq!(
        fs::read_to_string(env.repo.join("my-scratch-notes.txt")).unwrap(),
        "keep me safe\n"
    );
}

#[test]
fn agy_lead_retries_once_without_tools_on_bash_denial() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("agy-lead-bash-retry");
    let count_file = env.root.join("agy.count");
    let args_log = env.root.join("agy-args.log");

    let agy = env.write_script(
        "retry-lead-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "1.6.1 (test)"
  exit 0
fi
if [ "${{1:-}}" = "usage" ]; then
  echo '{{"used_percent":10.0,"remaining_percent":90.0}}'
  exit 0
fi
printf 'ARGS:%s\n---\n' "$*" >> "{args_log}"
n=0
if [ -f "{count_file}" ]; then n=$(cat "{count_file}"); fi
n=$((n + 1))
echo "$n" > "{count_file}"
if [ "$n" -eq 1 ]; then
  echo '{{"conversation_id":"lead-deny-1","status":"SUCCESS","response":"","usage":{{"total_tokens":20}},"denied_actions":[{{"action":"command","display_name":"Bash"}}]}}'
else
  echo '{{"conversation_id":"lead-ok-2","status":"SUCCESS","response":"```json\n{{\"action\":\"reply\",\"reply\":\"Retried cleanly without Bash!\",\"rounds\":null,\"subagents\":[],\"summary_hint\":null}}\n```","usage":{{"total_tokens":25}},"denied_actions":[]}}'
fi
"#,
            count_file = count_file.display(),
            args_log = args_log.display(),
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"audit the entire project with 6 agents\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stdout.contains("Retried cleanly without Bash!"),
        "expected automatic no-tools retry reply: {stdout}"
    );
    assert!(
        stdout.contains("RETRY"),
        "expected RETRY status line: {stdout}"
    );
    let log = fs::read_to_string(&args_log).unwrap();
    assert!(
        log.contains("CRITICAL RETRY") && log.contains("--mode plan") && log.contains("--sandbox"),
        "retry must stay strictly in --mode plan --sandbox with no-tools prompt: {log}"
    );
}

#[test]
fn six_subagents_timeout_shows_clean_recovery_without_spam() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("subagent-pool-timeout");
    let count_file = env.root.join("lead.count");
    let agy = env.write_script(
        "pool-agy",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "1.6.1 (test)"
  exit 0
fi
if [ "${{1:-}}" = "usage" ]; then
  echo '{{"used_percent":10.0,"remaining_percent":90.0}}'
  exit 0
fi
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done
if echo "$prompt" | grep -q "pure coordinator router"; then
  echo '1' > "{count_file}"
  cat <<'JSON'
{{"conversation_id":"lead-6","status":"SUCCESS","response":"```json\n{{\"action\":\"discuss_with_agy\",\"reply\":\"Splitting into 6 specialists.\",\"rounds\":2,\"subagents\":[{{\"name\":\"sa-one\",\"role\":\"Role 1\",\"task\":\"t1\"}},{{\"name\":\"sa-two\",\"role\":\"Role 2\",\"task\":\"t2\"}},{{\"name\":\"sa-three\",\"role\":\"Role 3\",\"task\":\"t3\"}},{{\"name\":\"sa-four\",\"role\":\"Role 4\",\"task\":\"t4\"}},{{\"name\":\"sa-five\",\"role\":\"Role 5\",\"task\":\"t5\"}},{{\"name\":\"sa-six\",\"role\":\"Role 6\",\"task\":\"t6\"}}],\"summary_hint\":null}}\n```","usage":{{"total_tokens":30}},"denied_actions":[]}}
JSON
elif echo "$prompt" | grep -q "debate review\|reviewing AGY sub-agent outputs"; then
  echo '2' > "{count_file}"
  echo '{{"conversation_id":"lead-synth","status":"SUCCESS","response":"{{\"action\":\"conclude\",\"reply\":\"should not be called\",\"follow_ups\":[]}}"}}'
else
  # Fail immediately with a simulated timeout error on stderr (matches real timeout path).
  echo "'agy' exceeded timeout of 30s; child process group terminated" >&2
  exit 124
fi
"#,
            count_file = count_file.display(),
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"/timeout 30\n/concurrency 2\naudit with 6 agents\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("SUB-AGENT TIMEOUT"), "stdout: {stdout}");
    assert!(
        stdout.contains("ROUND STOPPED — NO REPLIES"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("6/6"), "stdout: {stdout}");
    // Lead synthesis must NOT have been wasted when 0/6 sub-agents replied.
    assert_eq!(fs::read_to_string(&count_file).unwrap().trim(), "1");
    // Raw timeout text must NOT be spammed 6 times under the tree.
    assert_eq!(stdout.matches("exceeded timeout of 30s").count(), 0);
}

#[test]
fn dual_engine_custom_claude_lead_and_agy_dev_round_trip() {
    let env = TestEnv::new("claude-lead-agy-dev");
    let claude_log = env.root.join("claude.args");
    let claude = env.write_script(
        "fake-claude",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then
  echo "claude 1.2.3 (test)"
  exit 0
fi
printf '%s\n' "$*" >> "{log}"
prompt=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "-p" ]; then prompt="$arg"; fi
  prev="$arg"
done
if echo "$prompt" | grep -q "bounded evidence"; then
  echo '{{"type":"result","is_error":false,"session_id":"cl-rev-1","result":"{{\"decision\":\"ACCEPT\",\"milestone_id\":\"M01-greeting\",\"summary\":\"Verified greeting file and passing check.\",\"revision_instructions\":null,\"next_milestone_id\":\"M02-followup\"}}","usage":{{"input_tokens":80,"output_tokens":30}}}}'
else
  echo '{{"type":"result","is_error":false,"session_id":"cl-plan-1","result":"{{\"milestone_id\":\"M01-greeting\",\"rationale\":\"Start with M01 via Claude Lead.\"}}","usage":{{"input_tokens":60,"output_tokens":20}}}}'
fi
"#,
            log = claude_log.display()
        ),
    );
    let agy = env.write_script(
        "fake-agy",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "1.6.1 (test)"
  exit 0
fi
printf 'hello world\n' > notes/greeting.txt
echo '{"conversation_id":"agy-conv-cl1","status":"SUCCESS","response":"{\"milestone_id\":\"M01-greeting\",\"status\":\"done\",\"summary\":\"Wrote notes/greeting.txt\",\"claimed_files\":[\"notes/greeting.txt\"],\"blocker\":null}","usage":{"input_tokens":90,"output_tokens":35,"total_tokens":125}}'
"#,
    );

    let cfg = env.write_config(Path::new("/nonexistent/codex"), &agy, "");
    let out = env.run_runner(&[
        "run",
        "--config",
        cfg.to_str().unwrap(),
        "--engine",
        "dual",
        "--lead-provider",
        "claude",
        "--dev-provider",
        "agy",
        "--claude-bin",
        claude.to_str().unwrap(),
        "--agy-bin",
        agy.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("ACCEPT"), "stdout: {stdout}");

    let args_text = fs::read_to_string(&claude_log).unwrap();
    assert!(
        args_text.contains("--permission-mode plan"),
        "Claude Lead must enforce --permission-mode plan: {args_text}"
    );
    assert!(
        !args_text.contains("dangerously-skip-permissions"),
        "Claude Lead must never pass bypass flags: {args_text}"
    );

    let cp_path = fs::read_dir(&env.state)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("checkpoint-"))
        })
        .expect("checkpoint file");
    let cp_text = fs::read_to_string(cp_path).unwrap();
    assert!(cp_text.contains(r#""status": "accepted""#), "cp: {cp_text}");
}

#[test]
fn interactive_shell_engine_pair_shorthand_and_verify_injects_context() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("shell-pair-verify");
    // Place a roadmap in state_dir so /verify run executes its real repo check.
    let agy = env.write_script(
        "fake-agy",
        r#"#!/usr/bin/env bash
if [ "${1:-}" = "--version" ]; then echo "1.6.1 (test)"; exit 0; fi
echo '{"conversation_id":"a1","status":"SUCCESS","response":"ok"}'
"#,
    );
    let prompt_log = env.root.join("claude.prompts");
    let claude = env.write_script(
        "fake-claude",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then echo "claude 1.2.3 (test)"; exit 0; fi
printf '%s\n---\n' "$*" >> "{log}"
echo '{{"type":"result","is_error":false,"session_id":"cl-chat-1","result":"{{\"action\":\"reply\",\"reply\":\"Verified check results received!\",\"rounds\":null,\"subagents\":[],\"summary_hint\":null}}","usage":{{"input_tokens":50,"output_tokens":15}}}}'
"#,
            log = prompt_log.display()
        ),
    );
    fs::create_dir_all(&env.state).unwrap();
    let cfg_body = format!(
        r#"worktree_path = "{repo}"
expected_branch = "main"
state_dir = "{state}"
allow_local_commit = false

[[milestones]]
id = "M01-readme"
title = "Verify README"
goal = "Check README exists"
instructions = "No edits"
allowed_paths = ["notes/"]

[[milestones.checks]]
name = "readme-exists"
program = "test"
args = ["-f", "notes/README.md"]
"#,
        repo = env.repo.display(),
        state = env.state.display(),
    );
    fs::write(env.state.join("roadmap.toml"), cfg_body).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--claude-bin",
            claude.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"/engine claude+agy\n/verify run\naudit with real check results\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stdout.contains("dual:claude+agy"),
        "expected dual:claude+agy confirmation: {stdout}"
    );
    assert!(
        stdout.contains("readme-exists  PASS"),
        "expected real /verify check PASS: {stdout}"
    );
    assert!(
        stdout.contains("snapshot attached"),
        "expected snapshot attached notice: {stdout}"
    );
    assert!(
        stdout.contains("Verified check results received!"),
        "expected Claude Lead chat reply: {stdout}"
    );

    let prefs_text = fs::read_to_string(env.state.join("preferences.toml")).unwrap();
    assert!(
        prefs_text.contains(r#"lead_provider = "claude""#)
            && prefs_text.contains(r#"dev_provider = "agy""#),
        "preferences.toml must persist lead_provider & dev_provider: {prefs_text}"
    );

    let logged = fs::read_to_string(&prompt_log).unwrap();
    assert!(
        logged.contains("Coordinator-Verified Local Check Results")
            && logged.contains("readme-exists")
            && logged.contains("passed=true"),
        "Claude Lead prompt must receive verified /verify snapshot: {logged}"
    );
}

#[test]
fn persistent_repo_memory_survives_restart_and_forgets_only_on_reset() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("persistent-memory");
    let prompt_log = env.root.join("agy.prompts");
    let agy = env.write_script(
        "fake-agy-mem",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then echo "1.6.1 (test)"; exit 0; fi
printf '===CALL===\n%s\n' "$*" >> "{log}"
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done
if echo "$prompt" | grep -q "Found allowNegative: true bug in services.service.ts"; then
  echo '{{"conversation_id":"mem-2","status":"SUCCESS","response":"```json\n{{\"action\":\"reply\",\"reply\":\"Ow sudda mathakai! Kalin audit eke services.service.ts allowNegative bug eka hamu una.\",\"rounds\":null,\"subagents\":[],\"summary_hint\":null}}\n```","usage":{{"total_tokens":40}}}}'
else
  echo '{{"conversation_id":"mem-1","status":"SUCCESS","response":"```json\n{{\"action\":\"reply\",\"reply\":\"Found allowNegative: true bug in services.service.ts\",\"rounds\":null,\"subagents\":[],\"summary_hint\":null}}\n```","usage":{{"total_tokens":35}}}}'
fi
"#,
            log = prompt_log.display()
        ),
    );

    let run_session = |input: &str| -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
            .args([
                "--worktree",
                env.repo.to_str().unwrap(),
                "--state-dir",
                env.state.to_str().unwrap(),
                "--engine",
                "agy-solo",
                "--codex-bin",
                "/nonexistent/codex",
                "--agy-bin",
                agy.to_str().unwrap(),
                "--no-color",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
        stdout
    };

    // Session 1: chat and exit normally — memory MUST persist to state_dir/memory.json.
    let s1 = run_session("Audit services.service.ts allowNegative bug\n/quit\n");
    assert!(s1.contains("Found allowNegative: true bug in services.service.ts"));
    assert!(s1.contains("Memory saved:"));
    assert!(env.state.join("memory.json").exists());

    // Session 2: fresh qtr restart in the same repo — MUST restore memory, support /memory search, and recall!
    let s2 = run_session("/memory\n/memory search allowNegative\nkalin wedak kiwa neda?\n/quit\n");
    assert!(
        s2.contains("restored 2 turn(s)"),
        "expected restored memory on startup: {s2}"
    );
    assert!(
        s2.contains("BM25 RECALL FOR 'allowNegative'"),
        "expected /memory search BM25 hit: {s2}"
    );
    assert!(
        s2.contains("Ow sudda mathakai!"),
        "expected Lead to recall Session 1 across restart: {s2}"
    );

    // Session 3: explicit /reset yes MUST delete memory.json.
    let s3 = run_session("/reset yes\n/quit\n");
    assert!(s3.contains("deleted memory.json"), "s3: {s3}");
    assert!(!env.state.join("memory.json").exists());

    // Session 4: fresh prompt after /reset MUST NOT receive old allowNegative memory.
    let _ = fs::remove_file(&prompt_log);
    let s4 = run_session("hello fresh session\n/quit\n");
    assert!(s4.contains("fresh · auto-saved per repo"), "s4: {s4}");
    let s4_prompt = fs::read_to_string(&prompt_log).unwrap();
    assert!(
        !s4_prompt.contains("allowNegative"),
        "after /reset, old memory must not leak into prompt: {s4_prompt}"
    );
}

#[test]
fn access_command_requires_confirmation_and_switches_subagent_mode() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("access-confirm");
    let args_log = env.root.join("agy.args");
    let agy = env.write_script(
        "fake-agy-access",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then echo "1.6.1 (test)"; exit 0; fi
printf '%s\n' "$*" >> "{log}"
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done
if echo "$prompt" | grep -q "reviewing AGY sub-agent outputs"; then
  echo '{{"conversation_id":"lead-acc-1","status":"SUCCESS","response":"{{\"action\":\"conclude\",\"reply\":\"Report generated cleanly in edit mode.\",\"follow_ups\":[]}}","usage":{{"total_tokens":30}}}}'
else
  echo '{{"conversation_id":"sa-acc-1","status":"SUCCESS","response":"Updated report in sandboxed edit mode.","usage":{{"total_tokens":25}}}}'
fi
"#,
            log = args_log.display()
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"/access edit\n/access edit yes\n/discuss 1 write audit report\n/readonly on\n/quit\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");

    // 1. Unconfirmed /access edit MUST be rejected.
    assert!(
        stdout.contains("confirmation required"),
        "expected confirmation gate: {stdout}"
    );
    // 2. Confirmed /access edit yes MUST unlock accept-edits + --sandbox.
    assert!(
        stdout.contains("switched to 'edit' (--mode accept-edits --sandbox"),
        "expected confirmed switch to edit: {stdout}"
    );
    // 3. Sub-agents spawned during /discuss MUST receive --mode accept-edits --sandbox.
    let log_text = fs::read_to_string(&args_log).unwrap();
    assert!(
        log_text.contains("--mode accept-edits") && log_text.contains("--sandbox"),
        "sub-agents must run with --mode accept-edits --sandbox: {log_text}"
    );
    assert!(
        !log_text.contains("dangerously"),
        "must never pass dangerously flags: {log_text}"
    );
    // 4. /readonly on MUST lock back to read-only and save to preferences.toml.
    assert!(
        stdout.contains("locked to 'read-only'"),
        "expected /readonly on lock: {stdout}"
    );
    let prefs_text = fs::read_to_string(env.state.join("preferences.toml")).unwrap();
    assert!(
        prefs_text.contains(r#"session_access = "read-only""#),
        "preferences.toml must persist read-only after /readonly on: {prefs_text}"
    );
}

#[test]
fn dev_service_supervisor_starts_reads_logs_and_stops_via_chat_and_slash() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("dev-supervisor");
    fs::create_dir_all(env.repo.join("apps/frontend")).unwrap();
    fs::write(
        env.repo.join("apps/frontend/package.json"),
        r#"{"name":"frontend","scripts":{"dev":"vite --port 43211"}}"#,
    )
    .unwrap();

    // Deterministic fake `npm` in env.bin (prepended to PATH) that simulates a live dev server.
    let _fake_npm = env.write_script(
        "npm",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "VITE ready in 42ms -> http://127.0.0.1:43211"
echo "DEBUG_KEY=sk-1234567890abcdef1234567890"
sleep 30
"#,
    );

    let prompt_log = env.root.join("lead.prompts");
    let agy = env.write_script(
        "fake-agy-dev",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then echo "1.6.1 (test)"; exit 0; fi
printf '%s\n' "$*" >> "{log}"
echo '{{"conversation_id":"lead-dev-1","status":"SUCCESS","response":"```json\n{{\"action\":\"stop_service\",\"reply\":\"Hari sudda, running background servers okkoma dan close karanawa.\",\"rounds\":null,\"subagents\":[],\"summary_hint\":null,\"service_names\":[\"all\"]}}\n```","usage":{{"total_tokens":35}}}}'
"#,
            log = prompt_log.display()
        ),
    );

    let path_env = format!(
        "{}:{}",
        env.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .env("PATH", path_env)
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"/dev\n/dev start frontend\n/dev start frontend yes\n/dev logs frontend\nokkoma servers close karanna\n/quit\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");

    assert!(
        stdout.contains("QTR BACKGROUND DEV SERVICES") && stdout.contains("frontend"),
        "expected detected frontend service: {stdout}"
    );
    assert!(
        stdout.contains("confirmation required"),
        "expected unconfirmed /dev start rejected: {stdout}"
    );
    assert!(
        stdout.contains("DEV RUNNING") && stdout.contains("http://127.0.0.1:43211"),
        "expected running service with detected URL: {stdout}"
    );
    assert!(
        stdout.contains("DEV LOGS · frontend") && stdout.contains("VITE ready in 42ms"),
        "expected /dev logs output: {stdout}"
    );
    assert!(
        stdout.contains("DEV STOPPED") && stdout.contains("stopped 1 service(s): frontend"),
        "expected Lead stop_service to cleanly stop frontend: {stdout}"
    );

    let logged_prompt = fs::read_to_string(&prompt_log).unwrap();
    assert!(
        logged_prompt.contains("frontend: RUNNING")
            && logged_prompt.contains("http://127.0.0.1:43211"),
        "Lead must see live running service status & URL in prompt: {logged_prompt}"
    );

    let svc_log = fs::read_to_string(env.state.join("services/frontend.log")).unwrap();
    assert!(!svc_log.contains("sk-1234567890"));
    assert!(svc_log.contains("REDACTED"));
}

#[test]
fn full_access_delegates_service_start_and_subagent_retry_session_only() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("full-access-delegated");
    fs::create_dir_all(env.repo.join("apps/frontend")).unwrap();
    fs::write(
        env.repo.join("apps/frontend/package.json"),
        r#"{"name":"frontend","scripts":{"dev":"vite --port 43212"}}"#,
    )
    .unwrap();

    let _fake_npm = env.write_script(
        "npm",
        r#"#!/usr/bin/env bash
set -euo pipefail
echo "VITE ready -> http://127.0.0.1:43212"
sleep 30
"#,
    );

    let subagent_args_log = env.root.join("subagent.args");
    let retry_count = env.root.join("retry.count");
    let agy = env.write_script(
        "fake-agy-full",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then echo "1.6.1 (test)"; exit 0; fi
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done
if echo "$prompt" | grep -q "pure coordinator router"; then
  echo '{{"conversation_id":"lead-f1","status":"SUCCESS","response":"```json\n{{\"action\":\"start_service\",\"reply\":\"Lead starting frontend automatically in full mode.\",\"rounds\":null,\"subagents\":[],\"summary_hint\":null,\"service_names\":[\"frontend\"]}}\n```","usage":{{"total_tokens":30}}}}'
elif echo "$prompt" | grep -q "reviewing an AGY permission denial"; then
  echo '{{"conversation_id":"lead-perm-1","status":"SUCCESS","response":"{{\"decision\":\"APPROVE_AUTO_SANDBOX\",\"reason\":\"Safe scoped check inside sandbox\",\"revised_task\":\"Run check safely inside sandbox\"}}","usage":{{"total_tokens":20}}}}'
elif echo "$prompt" | grep -q "reviewing AGY sub-agent outputs"; then
  echo '{{"conversation_id":"lead-deb-1","status":"SUCCESS","response":"{{\"action\":\"conclude\",\"reply\":\"Auto-approved sub-agent retry succeeded cleanly.\",\"follow_ups\":[]}}","usage":{{"total_tokens":25}}}}'
elif echo "$prompt" | grep -q "Retry for sub-agent"; then
  printf 'RETRY_ARGS:%s\n' "$*" >> "{log}"
  echo '{{"conversation_id":"sa-retry-ok","status":"SUCCESS","response":"Scoped sandbox check passed on retry.","usage":{{"total_tokens":25}}}}'
else
  printf 'INIT_ARGS:%s\n' "$*" >> "{log}"
  n=0
  if [ -f "{cnt}" ]; then n=$(cat "{cnt}"); fi
  n=$((n + 1))
  echo "$n" > "{cnt}"
  if [ "$n" -eq 1 ]; then
    echo '{{"conversation_id":"sa-deny-1","status":"SUCCESS","response":"","usage":{{"total_tokens":15}},"denied_actions":[{{"action":"command","display_name":"Bash"}}]}}'
  else
    echo '{{"conversation_id":"sa-ok-2","status":"SUCCESS","response":"Skills summary ok.","usage":{{"total_tokens":20}}}}'
  fi
fi
"#,
            log = subagent_args_log.display(),
            cnt = retry_count.display(),
        ),
    );

    let path_env = format!(
        "{}:{}",
        env.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let run_sess = |input: &str| -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
            .env("PATH", &path_env)
            .args([
                "--worktree",
                env.repo.to_str().unwrap(),
                "--state-dir",
                env.state.to_str().unwrap(),
                "--engine",
                "agy-solo",
                "--codex-bin",
                "/nonexistent/codex",
                "--agy-bin",
                agy.to_str().unwrap(),
                "--no-color",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
        stdout
    };

    // Session 1: test confirmation gate, Lead auto-start service, and Lead auto-approved sub-agent retry.
    let s1 = run_sess(
        "/access full\n/access full yes\nstart the frontend server\n/discuss 1 check sandbox retry\n/quit\n",
    );
    assert!(
        s1.contains("confirmation required"),
        "unconfirmed /access full must be rejected: {s1}"
    );
    assert!(
        s1.contains("switched to 'full' (Lead-delegated · session-only"),
        "expected confirmed switch to full: {s1}"
    );
    assert!(
        s1.contains("LEAD-APPROVED") && s1.contains("auto-starting 'frontend'"),
        "expected Lead-approved auto-start of frontend: {s1}"
    );
    assert!(
        s1.contains("DEV RUNNING") && s1.contains("http://127.0.0.1:43212"),
        "expected frontend running live: {s1}"
    );
    assert!(
        s1.contains("auto-approved [SA-") && s1.contains("retry in --mode auto --sandbox"),
        "expected Lead-approved auto-retry of denied sub-agent: {s1}"
    );

    let sa_log = fs::read_to_string(&subagent_args_log).unwrap();
    assert!(
        sa_log.contains("RETRY_ARGS:")
            && sa_log.contains("--mode auto")
            && sa_log.contains("--sandbox"),
        "retry must preserve --sandbox while using --mode auto: {sa_log}"
    );
    assert!(
        !sa_log.contains("dangerously"),
        "must never pass dangerously flags: {sa_log}"
    );

    // Ensure `full` was NEVER written to preferences.toml.
    if let Ok(prefs_raw) = fs::read_to_string(env.state.join("preferences.toml")) {
        assert!(
            !prefs_raw.contains(r#"session_access = "full""#),
            "full mode must be strictly session-only: {prefs_raw}"
        );
    }

    // Session 2: fresh launch MUST auto-lock back to safe read-only.
    let s2 = run_sess("/access\n/quit\n");
    assert!(
        s2.contains("access=read-only"),
        "fresh session after full must auto-lock back to read-only: {s2}"
    );
}

#[test]
fn skill_hub_import_disable_and_lead_per_subagent_routing() {
    use std::io::Write;
    use std::process::Stdio;

    let env = TestEnv::new("skill-hub-routing");
    let user_skills = env.root.join("user-skills");
    let ext_root = env.root.join("ext-skills");
    let ext_skill_dir = ext_root.join("rust-audit");
    fs::create_dir_all(&user_skills).unwrap();
    fs::create_dir_all(&ext_skill_dir).unwrap();
    fs::write(
        ext_skill_dir.join("SKILL.md"),
        "---\nname: rust-audit\ndescription: Audit Rust error handling and unsafe blocks\n---\nCheck every unwrap() and unsafe block.\n",
    )
    .unwrap();

    let lead_log = env.root.join("lead.prompts");
    let sa_dir = env.root.join("sa-prompts");
    fs::create_dir_all(&sa_dir).unwrap();
    let agy = env.write_script(
        "fake-agy-skills",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--version" ]; then echo "1.6.1 (test)"; exit 0; fi
prompt=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --print|--prompt|-p) prompt="$arg" ;;
  esac
  prev="$arg"
done
if echo "$prompt" | grep -q "pure coordinator router"; then
  printf '===LEAD===\n%s\n' "$prompt" >> "{lead_log}"
  cat <<'JSON'
{{"conversation_id":"lead-sk-1","status":"SUCCESS","response":"```json\n{{\"action\":\"discuss_with_agy\",\"reply\":\"Routing specific skills per sub-agent.\",\"rounds\":1,\"subagents\":[{{\"name\":\"auth-check\",\"role\":\"Security\",\"task\":\"Check auth\",\"skill\":\"security-audit\",\"skill_note\":\"focus strictly on RBAC\"}},{{\"name\":\"test-plan\",\"role\":\"TDD\",\"task\":\"Add tests\",\"skill\":\"tdd-feature\",\"skill_note\":null}},{{\"name\":\"general-qa\",\"role\":\"QA\",\"task\":\"General summary\",\"skill\":null,\"skill_note\":null}}],\"summary_hint\":null,\"service_names\":[]}}\n```","usage":{{"total_tokens":40}}}}
JSON
elif echo "$prompt" | grep -q "reviewing AGY sub-agent outputs"; then
  echo '{{"conversation_id":"lead-sk-2","status":"SUCCESS","response":"{{\"action\":\"conclude\",\"reply\":\"All 3 specialists completed with targeted skills.\",\"follow_ups\":[]}}","usage":{{"total_tokens":30}}}}'
else
  name="$(echo "$prompt" | sed -n 's/^Your name: //p' | head -n 1)"
  printf '%s' "$prompt" > "{sa_dir}/${{name}}.prompt"
  echo '{{"conversation_id":"sa-sk-ok","status":"SUCCESS","response":"Lane complete.","usage":{{"total_tokens":20}}}}'
fi
"#,
            lead_log = lead_log.display(),
            sa_dir = sa_dir.display()
        ),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .env("QTR_USER_SKILLS_DIR", &user_skills)
        .env("QTR_EXTERNAL_SKILLS_DIRS", &ext_root)
        .args([
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"/skill disable ui-ux-polish\n/skill search rust\n/skill import rust-audit\n/skill import rust-audit yes\n/skill show rust-audit\naudit auth and tests\n/skill remove rust-audit yes\n/quit\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");

    assert!(
        stdout.contains("disabled 'ui-ux-polish'"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("rust-audit") && stdout.contains("↓ import"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("confirmation required"),
        "import must confirm: {stdout}"
    );
    assert!(stdout.contains("SKILL INSTALLED"), "stdout: {stdout}");
    assert!(
        stdout.contains("SKILL PREVIEW · rust-audit"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("skill:security-audit"),
        "expected SA badge: {stdout}"
    );
    assert!(
        stdout.contains("skill:tdd-feature"),
        "expected SA badge: {stdout}"
    );
    assert!(stdout.contains("SKILL REMOVED"), "stdout: {stdout}");

    // Lead received compact enabled-only catalog: rust-audit visible, ui-ux-polish HIDDEN, no full bodies!
    let lead_p = fs::read_to_string(&lead_log).unwrap();
    assert!(
        lead_p.contains("Skill Routing Mode: AUTO"),
        "lead prompt: {lead_p}"
    );
    assert!(
        lead_p.contains("- rust-audit:"),
        "lead should see enabled rust-audit: {lead_p}"
    );
    assert!(
        lead_p.contains("- security-audit:"),
        "lead should see security-audit: {lead_p}"
    );
    assert!(
        !lead_p.contains("ui-ux-polish"),
        "disabled skill must be hidden from Lead: {lead_p}"
    );
    assert!(
        !lead_p.contains("Check every unwrap() and unsafe block."),
        "Lead prompt must NOT receive full skill body (progressive disclosure!): {lead_p}"
    );

    // Each sub-agent received ONLY its own assigned skill body (zero cross-contamination / zero waste).
    let auth_p = fs::read_to_string(sa_dir.join("auth-check.prompt")).unwrap();
    let tdd_p = fs::read_to_string(sa_dir.join("test-plan.prompt")).unwrap();
    let qa_p = fs::read_to_string(sa_dir.join("general-qa.prompt")).unwrap();

    assert!(
        auth_p.contains("Assigned Skill Pack: security-audit"),
        "{auth_p}"
    );
    assert!(auth_p.contains("focus strictly on RBAC"), "{auth_p}");
    assert!(
        !auth_p.contains("Assigned Skill Pack: tdd-feature"),
        "{auth_p}"
    );

    assert!(
        tdd_p.contains("Assigned Skill Pack: tdd-feature"),
        "{tdd_p}"
    );
    assert!(
        !tdd_p.contains("Assigned Skill Pack: security-audit"),
        "{tdd_p}"
    );

    assert!(
        !qa_p.contains("Assigned Skill Pack:"),
        "general-qa should get 0 skill tokens: {qa_p}"
    );
}

fn dead_pid() -> u32 {
    let mut child = Command::new("true").spawn().expect("spawn true");
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn worktree_lock_path(env: &TestEnv) -> PathBuf {
    let canonical = fs::canonicalize(&env.repo).unwrap();
    let mut hasher = DefaultHasher::new();
    canonical.hash(&mut hasher);
    env.state
        .join(format!("worktree-{:016x}.lock", hasher.finish()))
}

#[test]
fn blocked_run_reports_stale_lock_holder_and_keeps_lock() {
    let env = TestEnv::new("stale-lock-msg");
    let marker = env.root.join("called.marker");
    let codex = standard_fake_codex(&env, &marker, "ACCEPT", "null", 10);
    let agy = standard_fake_agy(&env, &marker, "hello world");
    let cfg = env.write_config(&codex, &agy, "");

    fs::create_dir_all(&env.state).unwrap();
    let lock_path = worktree_lock_path(&env);
    let pid = dead_pid();
    fs::write(&lock_path, format!("pid={pid}\n")).unwrap();

    let out = env.run_runner(&["--config", cfg.to_str().unwrap(), "--execute"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "stderr: {stderr}");
    assert!(stderr.contains("not running (stale)"), "stderr: {stderr}");
    assert!(stderr.contains("qtr doctor --fix"), "stderr: {stderr}");
    assert!(
        lock_path.exists(),
        "a blocked run must never delete the lock"
    );
    assert!(!marker.exists());
}

#[test]
fn doctor_fix_reclaims_only_confirmed_stale_locks() {
    let env = TestEnv::new("doctor-fix");
    let agy = env.write_script(
        "fix-agy",
        "#!/usr/bin/env bash\nif [ \"${1:-}\" = \"--version\" ]; then echo '1.6.1'; exit 0; fi\necho '{}'\n",
    );
    fs::create_dir_all(&env.state).unwrap();
    let stale = env.state.join("worktree-00000000000000aa.lock");
    let live = env.state.join("worktree-00000000000000bb.lock");
    fs::write(&stale, format!("pid={}\n", dead_pid())).unwrap();
    fs::write(&live, format!("pid={}\n", std::process::id())).unwrap();

    let base = |fix: bool| {
        let mut args = vec![
            "doctor",
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "/nonexistent/codex",
            "--agy-bin",
            agy.to_str().unwrap(),
            "--no-color",
        ];
        if fix {
            args.push("--fix");
        }
        env.run_runner(&args)
    };

    let report = base(false);
    let text = String::from_utf8_lossy(&report.stdout);
    assert!(text.contains("STALE"), "doctor output: {text}");
    assert!(
        stale.exists() && live.exists(),
        "plain doctor must not delete anything"
    );

    let fixed = base(true);
    let text = String::from_utf8_lossy(&fixed.stdout);
    assert!(text.contains("removed"), "doctor --fix output: {text}");
    assert!(!stale.exists(), "stale lock should be reclaimed");
    assert!(
        live.exists(),
        "lock held by a running pid must be preserved"
    );
}

#[test]
fn completions_subcommand_prints_scripts_and_rejects_unknown_shell() {
    let env = TestEnv::new("completions");
    let bash = env.run_runner(&["completions", "bash"]);
    assert!(bash.status.success());
    let text = String::from_utf8_lossy(&bash.stdout);
    assert!(text.contains("complete -F _qtr qtr"), "bash: {text}");
    assert!(text.contains("--fix"));

    let bad = env.run_runner(&["completions", "tcsh"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown shell"));
}
