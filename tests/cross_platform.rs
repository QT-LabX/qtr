//! Cross-platform integration smoke tests that run on Linux, macOS, and native Windows.
//! Zero bash scripts, zero Unix permissions APIs — pure Rust + real `qtr` & `git` binaries.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRepo {
    root: PathBuf,
    repo: PathBuf,
    state: PathBuf,
}

impl TempRepo {
    fn new(name: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("qtr-xplat-{name}-{}-{ts}-{id}", std::process::id()));
        let repo = root.join("repo");
        let state = root.join("state");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&state).unwrap();

        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "ci@example.invalid"]);
        run_git(&repo, &["config", "user.name", "CI Runner"]);
        fs::write(repo.join("README.md"), "# synthetic\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial commit"]);

        Self { root, repo, state }
    }

    fn qtr(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_qtr"))
            .args(args)
            .output()
            .expect("run qtr binary")
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn version_help_and_completions_work_on_all_oses() {
    let env = TempRepo::new("cli");

    let ver = env.qtr(&["--version"]);
    assert!(ver.status.success());
    let ver_txt = String::from_utf8_lossy(&ver.stdout);
    assert!(
        ver_txt.starts_with(&format!("qtr {}", env!("CARGO_PKG_VERSION"))),
        "version: {ver_txt}"
    );

    let help = env.qtr(&["--help"]);
    assert!(help.status.success());
    let help_txt = String::from_utf8_lossy(&help.stdout);
    assert!(help_txt.contains("completions"));
    assert!(help_txt.contains("--fix"));

    for sh in ["bash", "zsh", "fish", "powershell"] {
        let out = env.qtr(&["completions", sh]);
        assert!(out.status.success(), "shell {sh} failed");
        assert!(String::from_utf8_lossy(&out.stdout).contains("qtr"));
    }

    let bad = env.qtr(&["completions", "unknown-sh"]);
    assert!(!bad.status.success());
}

#[test]
fn init_and_doctor_detect_multi_stack_without_bash() {
    let env = TempRepo::new("detect");
    fs::write(
        env.repo.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(env.repo.join("apps/mobile")).unwrap();
    fs::write(
        env.repo.join("apps/mobile/pubspec.yaml"),
        "name: demo_mobile\n",
    )
    .unwrap();
    run_git(&env.repo, &["add", "."]);
    run_git(&env.repo, &["commit", "-m", "add stacks"]);

    let cfg = env.root.join("roadmap.toml");
    let init = env.qtr(&[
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
        init.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let toml_txt = fs::read_to_string(&cfg).unwrap();
    assert!(
        toml_txt.contains("cwd = \"apps/mobile\""),
        "generated roadmap should use forward slashes: {toml_txt}"
    );

    let doc = env.qtr(&[
        "doctor",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--engine",
        "agy-solo",
        "--codex-bin",
        "definitely-missing-codex-bin",
        "--agy-bin",
        "definitely-missing-agy-bin",
        "--no-color",
    ]);
    assert!(doc.status.success());
    let out = String::from_utf8_lossy(&doc.stdout);
    assert!(out.contains("rust"), "doctor: {out}");
    assert!(out.contains("flutter"), "doctor: {out}");
}

#[test]
fn doctor_fix_backs_up_unreadable_preferences_on_all_oses() {
    let env = TempRepo::new("prefs-fix");
    let prefs_path = env.state.join("preferences.toml");
    fs::write(&prefs_path, "this is [[[ not valid toml").unwrap();

    let fixed = env.qtr(&[
        "doctor",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--engine",
        "agy-solo",
        "--codex-bin",
        "definitely-missing-codex-bin",
        "--agy-bin",
        "definitely-missing-agy-bin",
        "--fix",
        "--no-color",
    ]);
    assert!(fixed.status.success());
    assert!(env.state.join("preferences.toml.bak").exists());
    assert!(!prefs_path.exists());
}

#[test]
fn diff_and_rollback_dry_run_work_without_bash() {
    let env = TempRepo::new("git-dry");
    fs::write(env.repo.join("notes.txt"), "second commit\n").unwrap();
    run_git(&env.repo, &["add", "."]);
    run_git(&env.repo, &["commit", "-m", "second"]);

    let diff = env.qtr(&[
        "diff",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--ref",
        "HEAD~1",
        "--no-color",
    ]);
    assert!(diff.status.success());
    assert!(String::from_utf8_lossy(&diff.stdout).contains("notes.txt"));

    let rb = env.qtr(&[
        "rollback",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--ref",
        "HEAD~1",
        "--no-color",
    ]);
    assert!(rb.status.success());
    assert!(
        env.repo.join("notes.txt").exists(),
        "dry-run must not revert"
    );
}

#[test]
fn policy_audit_worktree_and_pr_commands_work_on_all_oses() {
    let env = TempRepo::new("phase3");

    // 1. Policy init + check
    let p_init = env.qtr(&[
        "policy",
        "init",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(p_init.status.success());
    assert!(env.repo.join("qtr.policy.toml").exists());

    let p_check = env.qtr(&[
        "policy",
        "check",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(p_check.status.success());

    // 2. Audit log verify on empty state dir
    let a_verify = env.qtr(&[
        "audit",
        "verify",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(a_verify.status.success());
    assert!(String::from_utf8_lossy(&a_verify.stdout).contains("VERIFIED"));

    // 3. Worktree dry-run then create + list + remove (creates audit entries)
    let wt_dry = env.qtr(&[
        "worktree",
        "create",
        "M01_demo",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(wt_dry.status.success());
    assert!(!env.repo.join(".qtr-worktrees/M01_demo").exists());

    let wt_create = env.qtr(&[
        "worktree",
        "create",
        "M01_demo",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(
        wt_create.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&wt_create.stderr)
    );
    assert!(env.repo.join(".qtr-worktrees/M01_demo").exists());

    // Audit chain should now contain worktree_created and verify intact!
    let a_after = env.qtr(&[
        "audit",
        "tail",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(a_after.status.success());
    assert!(String::from_utf8_lossy(&a_after.stdout).contains("worktree_created"));

    let wt_rm = env.qtr(&[
        "worktree",
        "remove",
        "M01_demo",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(wt_rm.status.success());

    // 4. GitHub PR dry-run preview (never calls `gh` without --execute)
    let pr = env.qtr(&[
        "pr",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(pr.status.success());
    assert!(String::from_utf8_lossy(&pr.stdout).contains("DRY RUN PREVIEW"));
}

#[test]
fn audit_fixes_enforce_nested_env_diff_cap_tamper_block_and_repeat_doctor_fix() {
    let env = TempRepo::new("audit-fixes");

    // 1. Nested apps/api/.env blocked by basename rule ".env"
    fs::write(
        env.repo.join("qtr.policy.toml"),
        "forbidden_paths = [\".env\"]\nmax_diff_lines = 2\n",
    )
    .unwrap();
    fs::create_dir_all(env.repo.join("apps/api")).unwrap();
    fs::write(env.repo.join("apps/api/.env"), "SECRET=demo\n").unwrap();
    let nested_fail = env.qtr(&[
        "policy",
        "check",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(
        !nested_fail.status.success(),
        "nested apps/api/.env must violate policy"
    );
    let _ = fs::remove_file(env.repo.join("apps/api/.env"));

    // 2. Tracked diff exceeding max_diff_lines fails policy check
    fs::write(env.repo.join("README.md"), "line1\nline2\nline3\nline4\n").unwrap();
    let diff_fail = env.qtr(&[
        "policy",
        "check",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(
        !diff_fail.status.success(),
        "diff over max_diff_lines must violate policy"
    );
    run_git(&env.repo, &["checkout", "--", "README.md"]);

    // 3. Worktree dry-run warns when .qtr-worktrees/ is not gitignored
    let wt_dry = env.qtr(&[
        "worktree",
        "create",
        "M02_check",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(wt_dry.status.success());
    assert!(String::from_utf8_lossy(&wt_dry.stdout).contains(".gitignore"));

    // 4. Tampered audit log blocks `qtr pr --execute` and fails `qtr audit verify`
    fs::write(env.state.join("audit.jsonl"), "{corrupted-json\n").unwrap();
    let a_bad = env.qtr(&[
        "audit",
        "verify",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--no-color",
    ]);
    assert!(!a_bad.status.success());

    let pr_bad = env.qtr(&[
        "pr",
        "--worktree",
        env.repo.to_str().unwrap(),
        "--state-dir",
        env.state.to_str().unwrap(),
        "--execute",
        "--no-color",
    ]);
    assert!(!pr_bad.status.success());
    assert!(
        String::from_utf8_lossy(&pr_bad.stderr).contains("audit chain verification failed"),
        "stderr: {}",
        String::from_utf8_lossy(&pr_bad.stderr)
    );

    // 5. Running `doctor --fix` twice with corrupt prefs succeeds cleanly even if .bak exists
    for _ in 0..2 {
        fs::write(env.state.join("preferences.toml"), "invalid = [[[ toml").unwrap();
        let fix = env.qtr(&[
            "doctor",
            "--worktree",
            env.repo.to_str().unwrap(),
            "--state-dir",
            env.state.to_str().unwrap(),
            "--engine",
            "agy-solo",
            "--codex-bin",
            "definitely-missing-codex-bin",
            "--agy-bin",
            "definitely-missing-agy-bin",
            "--fix",
            "--no-color",
        ]);
        assert!(fix.status.success());
        assert!(env.state.join("preferences.toml.bak").exists());
        assert!(!env.state.join("preferences.toml").exists());
    }
}

#[test]
fn interactive_shell_opens_cleanly_in_empty_non_git_folder() {
    use std::io::Write;
    use std::process::Stdio;

    let root = std::env::temp_dir().join(format!(
        "qtr-nongit-empty-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let state = root.join("state");
    let empty_ws = root.join("empty-project");
    fs::create_dir_all(&empty_ws).unwrap();
    fs::create_dir_all(&state).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_qtr"))
        .args([
            "--worktree",
            empty_ws.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--dry-run",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qtr in non-git dir");

    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "/git");
        let _ = writeln!(stdin, "/quit");
    }
    let out = child.wait_with_output().expect("wait qtr");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "qtr should open cleanly in non-git folder!\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("greenfield"), "stdout: {stdout}");
    assert!(stdout.contains("NOT a Git repository"), "stdout: {stdout}");

    let _ = fs::remove_dir_all(&root);
}
