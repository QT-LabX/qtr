use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{RunnerError, StopKind};
use crate::limits::QuotaInfo;
use crate::platform::{open_private_create_new, open_private_write, set_private_dir_permissions};
use crate::sanitize::sanitize_and_truncate;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Telemetry {
    pub codex_plan_calls: u32,
    pub codex_review_calls: u32,
    pub agy_impl_calls: u32,
    pub agy_correction_calls: u32,
    pub total_model_calls: u32,
    pub elapsed_ms: u64,
    pub reported_input_tokens: Option<u64>,
    pub reported_output_tokens: Option<u64>,
    pub reported_total_tokens: Option<u64>,
    #[serde(default)]
    pub codex_reported_tokens: Option<u64>,
    #[serde(default)]
    pub agy_reported_tokens: Option<u64>,
    #[serde(default)]
    pub codex_quota: Option<QuotaInfo>,
    #[serde(default)]
    pub agy_quota: Option<QuotaInfo>,
}

impl Telemetry {
    pub fn add_tokens(&mut self, input: Option<u64>, output: Option<u64>, total: Option<u64>) {
        if let Some(v) = input {
            self.reported_input_tokens = Some(self.reported_input_tokens.unwrap_or(0) + v);
        }
        if let Some(v) = output {
            self.reported_output_tokens = Some(self.reported_output_tokens.unwrap_or(0) + v);
        }
        let added_total = total.or_else(|| match (input, output) {
            (Some(i), Some(o)) => Some(i + o),
            _ => None,
        });
        if let Some(v) = added_total {
            self.reported_total_tokens = Some(self.reported_total_tokens.unwrap_or(0) + v);
        }
    }

    pub fn add_codex_tokens(
        &mut self,
        input: Option<u64>,
        output: Option<u64>,
        total: Option<u64>,
    ) {
        self.add_tokens(input, output, total);
        let added_total = total.or_else(|| match (input, output) {
            (Some(i), Some(o)) => Some(i + o),
            _ => None,
        });
        if let Some(v) = added_total {
            self.codex_reported_tokens = Some(self.codex_reported_tokens.unwrap_or(0) + v);
        }
    }

    pub fn add_agy_tokens(&mut self, input: Option<u64>, output: Option<u64>, total: Option<u64>) {
        self.add_tokens(input, output, total);
        let added_total = total.or_else(|| match (input, output) {
            (Some(i), Some(o)) => Some(i + o),
            _ => None,
        });
        if let Some(v) = added_total {
            self.agy_reported_tokens = Some(self.agy_reported_tokens.unwrap_or(0) + v);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedCheck {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub exit_code: Option<i32>,
    pub passed: bool,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCommitRecord {
    pub milestone_id: String,
    pub sha: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub run_id: String,
    pub status: String,
    pub phase: String,
    pub worktree_path: String,
    pub branch: String,
    pub starting_head: String,
    #[serde(default)]
    pub policy_identity: Option<String>,
    #[serde(default)]
    pub candidate_identity: Option<String>,
    pub milestone_id: Option<String>,
    #[serde(default)]
    pub completed_milestones: Vec<String>,
    #[serde(default)]
    pub local_commits: Vec<LocalCommitRecord>,
    pub plan_rationale: Option<String>,
    pub changed_paths: Vec<String>,
    pub diff_stat: String,
    pub checks: Vec<RecordedCheck>,
    pub last_review_decision: Option<String>,
    pub last_review_summary: Option<String>,
    pub recommended_next_milestone_id: Option<String>,
    pub revision_instructions: Option<String>,
    #[serde(default)]
    pub agy_conversation_id: Option<String>,
    #[serde(default)]
    pub engine_mode: Option<String>,
    #[serde(default)]
    pub last_qa_notes: Option<String>,
    #[serde(default)]
    pub milestone_review_calls: u32,
    #[serde(default)]
    pub milestone_correction_calls: u32,
    pub stop_reason: Option<String>,
    pub telemetry: Telemetry,
    pub updated_epoch_secs: u64,
}

impl Checkpoint {
    pub fn new(run_id: String, worktree: &Path, branch: String, starting_head: String) -> Self {
        Self {
            run_id,
            status: "running".to_string(),
            phase: "preflight_passed".to_string(),
            worktree_path: worktree.display().to_string(),
            branch,
            starting_head,
            policy_identity: None,
            candidate_identity: None,
            milestone_id: None,
            completed_milestones: Vec::new(),
            local_commits: Vec::new(),
            plan_rationale: None,
            changed_paths: Vec::new(),
            diff_stat: String::new(),
            checks: Vec::new(),
            last_review_decision: None,
            last_review_summary: None,
            recommended_next_milestone_id: None,
            revision_instructions: None,
            agy_conversation_id: None,
            engine_mode: None,
            last_qa_notes: None,
            milestone_review_calls: 0,
            milestone_correction_calls: 0,
            stop_reason: None,
            telemetry: Telemetry::default(),
            updated_epoch_secs: now_epoch_secs(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, RunnerError> {
        let raw = fs::read_to_string(path).map_err(|e| {
            RunnerError::new(
                StopKind::PreflightFailed,
                format!("failed to read checkpoint {}: {e}", path.display()),
            )
        })?;
        serde_json::from_str(&raw).map_err(|e| {
            RunnerError::new(
                StopKind::PreflightFailed,
                format!("invalid checkpoint JSON {}: {e}", path.display()),
            )
        })
    }
}

pub struct StateStore {
    pub dir: PathBuf,
    pub checkpoint_path: PathBuf,
    pub log_path: PathBuf,
}

impl StateStore {
    pub fn init(state_dir: &Path, run_id: &str) -> Result<Self, RunnerError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("failed to create state dir {}: {e}", state_dir.display()),
            )
        })?;
        set_private_dir_permissions(state_dir);

        let checkpoint_path = state_dir.join(format!("checkpoint-{run_id}.json"));
        let log_path = state_dir.join(format!("run-{run_id}.log.jsonl"));

        Ok(Self {
            dir: state_dir.to_path_buf(),
            checkpoint_path,
            log_path,
        })
    }

    pub fn save_checkpoint(&self, cp: &mut Checkpoint) -> Result<(), RunnerError> {
        cp.updated_epoch_secs = now_epoch_secs();
        let json = serde_json::to_string_pretty(cp).map_err(|e| {
            RunnerError::new(StopKind::IoError, format!("serialize checkpoint: {e}"))
        })?;
        let tmp = self.dir.join(format!(".checkpoint-{}.tmp", cp.run_id));
        {
            let mut file = open_private_write(&tmp, true).map_err(|e| {
                RunnerError::new(
                    StopKind::IoError,
                    format!("open temp checkpoint {}: {e}", tmp.display()),
                )
            })?;
            file.write_all(json.as_bytes()).map_err(|e| {
                RunnerError::new(StopKind::IoError, format!("write temp checkpoint: {e}"))
            })?;
            file.sync_all().map_err(|e| {
                RunnerError::new(StopKind::IoError, format!("sync temp checkpoint: {e}"))
            })?;
        }
        fs::rename(&tmp, &self.checkpoint_path).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("commit checkpoint {}: {e}", self.checkpoint_path.display()),
            )
        })?;
        Ok(())
    }

    pub fn log_event(&self, event: &str, detail: &str) {
        let entry = serde_json::json!({
            "ts": now_epoch_secs(),
            "event": event,
            "detail": sanitize_and_truncate(detail, 1024),
        });
        if let Ok(mut file) = open_private_write(&self.log_path, false) {
            let _ = writeln!(file, "{entry}");
        }
    }

    pub fn ledger_path(&self) -> PathBuf {
        self.dir.join("ledger.json")
    }

    pub fn load_ledger(&self) -> MilestoneLedger {
        Self::load_ledger_from(&self.dir)
    }

    pub fn load_ledger_from(state_dir: &Path) -> MilestoneLedger {
        let path = state_dir.join("ledger.json");
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<MilestoneLedger>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save_ledger(&self, ledger: &MilestoneLedger) -> Result<(), RunnerError> {
        let path = self.ledger_path();
        let tmp = self.dir.join(format!("ledger-{}.tmp", std::process::id()));
        let json = serde_json::to_string_pretty(ledger).map_err(|e| {
            RunnerError::new(StopKind::IoError, format!("serialize ledger failed: {e}"))
        })?;
        let mut file = open_private_write(&tmp, true).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("open temp ledger {}: {e}", tmp.display()),
            )
        })?;
        file.write_all(json.as_bytes()).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("write temp ledger {}: {e}", tmp.display()),
            )
        })?;
        file.sync_all().map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("sync temp ledger {}: {e}", tmp.display()),
            )
        })?;
        fs::rename(&tmp, &path).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("commit ledger {}: {e}", path.display()),
            )
        })?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MilestoneLedger {
    #[serde(default)]
    pub completed: Vec<LedgerCompletedEntry>,
    #[serde(default)]
    pub active: Option<LedgerActiveMilestone>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerCompletedEntry {
    pub milestone_id: String,
    pub summary: String,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub engine_mode: Option<String>,
    #[serde(default)]
    pub lead_reviews: u32,
    #[serde(default)]
    pub dev_fixes: u32,
    #[serde(default)]
    pub checks_passed: usize,
    #[serde(default)]
    pub checks_total: usize,
    pub completed_epoch_secs: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LedgerActiveMilestone {
    pub milestone_id: String,
    #[serde(default)]
    pub engine_mode: Option<String>,
    #[serde(default)]
    pub agy_conversation_id: Option<String>,
    #[serde(default)]
    pub agy_dev_conversation_id: Option<String>,
    #[serde(default)]
    pub agy_lead_conversation_id: Option<String>,
    #[serde(default)]
    pub prior_revise_requests: Vec<String>,
    #[serde(default)]
    pub last_agy_summary: Option<String>,
    #[serde(default)]
    pub last_qa_notes: Option<String>,
    pub updated_epoch_secs: u64,
}

impl MilestoneLedger {
    pub fn ensure_active(&mut self, milestone_id: &str) -> &mut LedgerActiveMilestone {
        let same = self
            .active
            .as_ref()
            .is_some_and(|a| a.milestone_id == milestone_id);
        if !same {
            self.active = Some(LedgerActiveMilestone {
                milestone_id: milestone_id.to_string(),
                engine_mode: None,
                agy_conversation_id: None,
                agy_dev_conversation_id: None,
                agy_lead_conversation_id: None,
                prior_revise_requests: Vec::new(),
                last_agy_summary: None,
                last_qa_notes: None,
                updated_epoch_secs: now_epoch_secs(),
            });
        }
        let active = self.active.as_mut().expect("active just set");
        active.updated_epoch_secs = now_epoch_secs();
        active
    }

    pub fn set_engine_mode(&mut self, milestone_id: &str, mode: &str) {
        let active = self.ensure_active(milestone_id);
        active.engine_mode = Some(mode.to_string());
    }

    pub fn record_agy_turn(
        &mut self,
        milestone_id: &str,
        conversation_id: Option<&str>,
        summary: &str,
    ) {
        let active = self.ensure_active(milestone_id);
        if let Some(cid) = conversation_id
            && !cid.trim().is_empty()
        {
            let clean = sanitize_and_truncate(cid.trim(), 128);
            active.agy_conversation_id = Some(clean.clone());
            active.agy_dev_conversation_id = Some(clean);
        }
        active.last_agy_summary = Some(sanitize_and_truncate(summary, 400));
    }

    /// Records the AGY Lead conversation ID strictly separate from `agy_dev_conversation_id`.
    #[allow(dead_code)]
    pub fn record_lead_conversation_id(&mut self, milestone_id: &str, conversation_id: &str) {
        if conversation_id.trim().is_empty() {
            return;
        }
        let active = self.ensure_active(milestone_id);
        let clean = sanitize_and_truncate(conversation_id.trim(), 128);
        if active.agy_dev_conversation_id.as_deref() == Some(clean.as_str()) {
            // Hard invariant: never cross-contaminate Lead and Dev conversation IDs.
            return;
        }
        active.agy_lead_conversation_id = Some(clean);
    }

    pub fn record_qa_notes(&mut self, milestone_id: &str, notes: &str) {
        let active = self.ensure_active(milestone_id);
        active.last_qa_notes = Some(sanitize_and_truncate(notes, 1800));
    }

    pub fn record_revise(&mut self, milestone_id: &str, summary: &str, instructions: &str) {
        let active = self.ensure_active(milestone_id);
        let entry = sanitize_and_truncate(
            &format!("{} — {}", summary.trim(), instructions.trim()),
            450,
        );
        if !entry.is_empty() && !active.prior_revise_requests.contains(&entry) {
            active.prior_revise_requests.push(entry);
            if active.prior_revise_requests.len() > 6 {
                active.prior_revise_requests.remove(0);
            }
        }
    }

    #[allow(dead_code)]
    pub fn record_completed(
        &mut self,
        milestone_id: &str,
        summary: &str,
        commit_sha: Option<String>,
    ) {
        self.record_completed_detailed(milestone_id, summary, commit_sha, None, 0, 0, 0, 0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_completed_detailed(
        &mut self,
        milestone_id: &str,
        summary: &str,
        commit_sha: Option<String>,
        engine_mode: Option<String>,
        lead_reviews: u32,
        dev_fixes: u32,
        checks_passed: usize,
        checks_total: usize,
    ) {
        self.completed.retain(|c| c.milestone_id != milestone_id);
        self.completed.push(LedgerCompletedEntry {
            milestone_id: milestone_id.to_string(),
            summary: sanitize_and_truncate(summary, 300),
            commit_sha,
            engine_mode,
            lead_reviews,
            dev_fixes,
            checks_passed,
            checks_total,
            completed_epoch_secs: now_epoch_secs(),
        });
        if self.completed.len() > 32 {
            self.completed.remove(0);
        }
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.milestone_id == milestone_id)
        {
            self.active = None;
        }
    }
}

/// Liveness verdict for a worktree lock file, derived from its recorded `pid=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockVerdict {
    /// The recorded process is running: the lock is genuinely held.
    Live,
    /// The recorded process no longer exists: the lock is safe to reclaim.
    Stale,
    /// Missing/unparsable pid or platform cannot tell: never reclaim automatically.
    Unknown,
}

/// Parses `pid=<n>` from a lock file body.
pub fn parse_lock_pid(body: &str) -> Option<u32> {
    body.lines()
        .find_map(|l| l.trim().strip_prefix("pid="))
        .and_then(|v| v.trim().parse::<u32>().ok())
}

pub fn lock_verdict(path: &Path) -> (LockVerdict, Option<u32>) {
    let pid = fs::read_to_string(path)
        .ok()
        .and_then(|b| parse_lock_pid(&b));
    let verdict = match pid.and_then(crate::platform::process_alive) {
        Some(true) => LockVerdict::Live,
        Some(false) => LockVerdict::Stale,
        None => LockVerdict::Unknown,
    };
    (verdict, pid)
}

/// Lists `worktree-*.lock` files in `state_dir` with their liveness verdicts.
pub fn list_locks(state_dir: &Path) -> Vec<(PathBuf, LockVerdict, Option<u32>)> {
    let Ok(entries) = fs::read_dir(state_dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, LockVerdict, Option<u32>)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("worktree-") && n.ends_with(".lock"))
        })
        .map(|p| {
            let (v, pid) = lock_verdict(&p);
            (p, v, pid)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Removes only locks whose recorded process is confirmed dead. Never touches live/unknown locks.
pub fn reclaim_stale_locks(state_dir: &Path) -> Vec<(PathBuf, u32)> {
    let mut removed = Vec::new();
    for (path, verdict, pid) in list_locks(state_dir) {
        if verdict == LockVerdict::Stale
            && let Some(pid) = pid
            && fs::remove_file(&path).is_ok()
        {
            removed.push((path, pid));
        }
    }
    removed
}

pub struct WorktreeLock {
    path: PathBuf,
    _file: File,
}

impl WorktreeLock {
    /// Creates an exclusive lock file tied to the canonical worktree path.
    /// Fails closed if any lock file already exists (owner inspects stale locks manually).
    pub fn acquire(state_dir: &Path, worktree: &Path) -> Result<Self, RunnerError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("failed to create state dir {}: {e}", state_dir.display()),
            )
        })?;
        set_private_dir_permissions(state_dir);

        let canonical = fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
        let mut hasher = DefaultHasher::new();
        canonical.hash(&mut hasher);
        let lock_path = state_dir.join(format!("worktree-{:016x}.lock", hasher.finish()));

        let mut file = open_private_create_new(&lock_path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    let (verdict, pid) = lock_verdict(&lock_path);
                    let hint = match (verdict, pid) {
                        (LockVerdict::Stale, Some(p)) => format!(
                            "holder pid {p} is not running (stale) — run `qtr doctor --fix` to reclaim it"
                        ),
                        (LockVerdict::Live, Some(p)) => {
                            format!("holder pid {p} is still running")
                        }
                        _ => "holder liveness unknown — inspect and remove manually only if stale"
                            .to_string(),
                    };
                    RunnerError::new(
                        StopKind::LockHeld,
                        format!(
                            "another run holds lock {} for worktree {} ({hint})",
                            lock_path.display(),
                            canonical.display()
                        ),
                    )
                } else {
                    RunnerError::new(
                        StopKind::IoError,
                        format!("failed to create lock {}: {e}", lock_path.display()),
                    )
                }
            })?;

        let content = format!(
            "pid={}\nworktree={}\nstarted_epoch={}\n",
            std::process::id(),
            canonical.display(),
            now_epoch_secs()
        );
        let _ = file.write_all(content.as_bytes());
        let _ = file.sync_all();

        Ok(Self {
            path: lock_path,
            _file: file,
        })
    }
}

impl Drop for WorktreeLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn find_latest_checkpoint(state_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(state_dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.starts_with("checkpoint-") || !name.ends_with(".json") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| modified >= *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn make_run_id() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{}-{}-{}",
        dur.as_secs(),
        dur.subsec_millis(),
        std::process::id()
    )
}
