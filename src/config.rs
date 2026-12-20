use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{RunnerError, StopKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum EngineMode {
    #[default]
    Dual,
    AgySolo,
    NoCodex,
}

impl EngineMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dual => "dual",
            Self::AgySolo => "agy-solo",
            Self::NoCodex => "no-codex",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dual" | "codex" | "codex-agy" => Ok(Self::Dual),
            "agy-solo" | "agy" | "solo" | "agy-only" => Ok(Self::AgySolo),
            "no-codex" | "manual" | "saved-plan" => Ok(Self::NoCodex),
            other => Err(RunnerError::new(
                StopKind::ConfigError,
                format!("unknown engine mode '{other}' (expected dual, agy-solo, or no-codex)"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LeadProvider {
    #[default]
    Codex,
    Agy,
    Claude,
    Gemini,
}

impl LeadProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "codex" => Ok(Self::Codex),
            "agy" | "agy-lead" => Ok(Self::Agy),
            "claude" | "claude-code" => Ok(Self::Claude),
            "gemini" | "gemini-cli" => Ok(Self::Gemini),
            other => Err(RunnerError::new(
                StopKind::ConfigError,
                format!("unknown lead provider '{other}' (expected codex, agy, claude, or gemini)"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SessionAccess {
    #[default]
    ReadOnly,
    Edit,
    Auto,
    /// Session-only Lead-delegated access: Lead may auto-approve repo-detected dev service
    /// starts/stops, bounded sandboxed retries, and sub-agent technical clarifications while
    /// `--sandbox` remains strictly enforced and `git push`/destructive actions remain blocked.
    Full,
}

impl SessionAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Edit => "edit",
            Self::Auto => "auto",
            Self::Full => "full",
        }
    }

    pub fn agy_subagent_mode(self) -> &'static str {
        match self {
            Self::ReadOnly => "plan",
            Self::Edit => "accept-edits",
            Self::Auto | Self::Full => "auto",
        }
    }

    pub fn is_lead_delegated(self) -> bool {
        matches!(self, Self::Full)
    }

    pub fn parse_str(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read-only" | "readonly" | "ro" | "plan" | "safe" => Ok(Self::ReadOnly),
            "edit" | "write" | "accept-edits" | "edits" => Ok(Self::Edit),
            "auto" | "sandbox-auto" => Ok(Self::Auto),
            "full" | "lead-full" | "lead-approved" | "delegated" => Ok(Self::Full),
            other => Err(RunnerError::new(
                StopKind::ConfigError,
                format!("unknown access mode '{other}' (expected read-only, edit, auto, or full)"),
            )),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ReadOnly => "Strict read-only (--mode plan --sandbox · no file edits, no shell)",
            Self::Edit => "Sandboxed file edits (--mode accept-edits --sandbox · no Bash)",
            Self::Auto => {
                "Sandboxed edits + local commands (--mode auto --sandbox · owner confirms services)"
            }
            Self::Full => {
                "Lead-delegated auto-approvals (session-only · --mode auto --sandbox · no git push)"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DevProvider {
    #[default]
    Agy,
    Claude,
    Gemini,
}

impl DevProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agy" => Ok(Self::Agy),
            "claude" | "claude-code" => Ok(Self::Claude),
            "gemini" | "gemini-cli" => Ok(Self::Gemini),
            other => Err(RunnerError::new(
                StopKind::ConfigError,
                format!("unknown dev provider '{other}' (expected agy, claude, or gemini)"),
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenericCliConfig {
    pub bin: String,
    #[serde(default)]
    pub model: Option<String>,
}

impl GenericCliConfig {
    pub fn claude_default() -> Self {
        Self {
            bin: "claude".to_string(),
            model: None,
        }
    }

    pub fn gemini_default() -> Self {
        Self {
            bin: "gemini".to_string(),
            model: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    #[serde(default)]
    pub mode: EngineMode,
    #[serde(default)]
    pub lead_provider: LeadProvider,
    #[serde(default)]
    pub dev_provider: DevProvider,
    #[serde(default = "default_true")]
    pub save_preference: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            mode: EngineMode::Dual,
            lead_provider: LeadProvider::Codex,
            dev_provider: DevProvider::Agy,
            save_preference: true,
        }
    }
}

impl EngineConfig {
    pub fn set_mode(&mut self, mode: EngineMode) {
        self.mode = mode;
        match mode {
            EngineMode::Dual => self.lead_provider = LeadProvider::Codex,
            EngineMode::AgySolo => self.lead_provider = LeadProvider::Agy,
            EngineMode::NoCodex => {}
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgyLeadConfig {
    #[serde(default = "default_agy_bin")]
    pub bin: String,
    #[serde(default = "default_agy_model")]
    pub model: String,
    #[serde(default = "default_agy_high_effort")]
    pub effort: String,
    #[serde(default = "default_plan_mode")]
    pub mode: String,
    #[serde(default = "default_true")]
    pub sandbox: bool,
    #[serde(default = "default_true")]
    pub disable_slash_commands: bool,
    #[serde(default)]
    pub no_server: bool,
    #[serde(default)]
    pub add_worktree_dir: bool,
    /// Optional reviewed read-only JSON settings file for AGY Lead (`--settings`).
    /// Kept strictly separate from the developer's `agy.settings_file`.
    #[serde(default)]
    pub settings_file: Option<PathBuf>,
}

impl Default for AgyLeadConfig {
    fn default() -> Self {
        Self {
            bin: default_agy_bin(),
            model: default_agy_model(),
            effort: default_agy_high_effort(),
            mode: default_plan_mode(),
            sandbox: true,
            disable_slash_commands: true,
            no_server: false,
            add_worktree_dir: false,
            settings_file: None,
        }
    }
}

/// Persisted per-repository user preferences under `<state_dir>/preferences.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnginePreferences {
    #[serde(default)]
    pub mode: Option<EngineMode>,
    #[serde(default)]
    pub lead_provider: Option<LeadProvider>,
    #[serde(default)]
    pub dev_provider: Option<DevProvider>,
    #[serde(default)]
    pub lead_model: Option<String>,
    #[serde(default)]
    pub lead_effort: Option<String>,
    #[serde(default)]
    pub dev_model: Option<String>,
    #[serde(default)]
    pub dev_effort: Option<String>,
    #[serde(default)]
    pub default_rounds: Option<u32>,
    #[serde(default)]
    pub approval_policy: Option<String>,
    #[serde(default)]
    pub commit_accepted: Option<bool>,
    #[serde(default)]
    pub show_quota: Option<bool>,
    #[serde(default)]
    pub qa_gate: Option<bool>,
    #[serde(default)]
    pub parallel_checks: Option<bool>,
    #[serde(default)]
    pub fail_fast: Option<bool>,
    #[serde(default)]
    pub active_skill: Option<String>,
    #[serde(default)]
    pub skill_mode: Option<String>,
    #[serde(default)]
    pub disabled_skills: Vec<String>,
    #[serde(default)]
    pub subagent_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_parallel_subagents: Option<usize>,
    #[serde(default)]
    pub session_access: Option<SessionAccess>,
    /// Per-provider Lead model memory (`codex` / `agy`) so switching engines never leaks a model
    /// id from one provider into another. `lead_model` stays as a legacy fallback.
    #[serde(default)]
    pub lead_models: std::collections::BTreeMap<String, String>,
}

impl EnginePreferences {
    pub fn load(state_dir: &Path) -> Option<Self> {
        let path = state_dir.join("preferences.toml");
        let raw = fs::read_to_string(path).ok()?;
        let mut prefs: Self = toml::from_str(&raw).ok()?;
        // `full` (Lead-delegated) is strictly session-only; never auto-restore across restarts.
        if prefs.session_access == Some(SessionAccess::Full) {
            prefs.session_access = Some(SessionAccess::ReadOnly);
        }
        Some(prefs)
    }

    pub fn save(&self, state_dir: &Path) -> Result<(), RunnerError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("create state dir {}: {e}", state_dir.display()),
            )
        })?;
        let mut safe_copy = self.clone();
        if safe_copy.session_access == Some(SessionAccess::Full) {
            safe_copy.session_access = None;
        }
        let path = state_dir.join("preferences.toml");
        let body = toml::to_string_pretty(&safe_copy).map_err(|e| {
            RunnerError::new(StopKind::IoError, format!("serialize preferences: {e}"))
        })?;
        fs::write(&path, body).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("write preferences {}: {e}", path.display()),
            )
        })?;
        Ok(())
    }

    pub fn clear(state_dir: &Path) -> Result<(), RunnerError> {
        let path = state_dir.join("preferences.toml");
        if path.exists() {
            fs::remove_file(&path).map_err(|e| {
                RunnerError::new(
                    StopKind::IoError,
                    format!("remove preferences {}: {e}", path.display()),
                )
            })?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub worktree_path: PathBuf,
    pub expected_branch: String,
    pub state_dir: PathBuf,
    #[serde(default)]
    pub allow_local_commit: bool,
    #[serde(default)]
    pub engine: EngineConfig,
    #[serde(default)]
    pub budgets: Budgets,
    #[serde(default)]
    pub codex: CodexConfig,
    #[serde(default)]
    pub agy_lead: AgyLeadConfig,
    #[serde(default)]
    pub agy: AgyConfig,
    #[serde(default = "GenericCliConfig::claude_default")]
    pub claude: GenericCliConfig,
    #[serde(default = "GenericCliConfig::gemini_default")]
    pub gemini: GenericCliConfig,
    pub milestones: Vec<MilestoneConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    #[serde(default = "default_one")]
    pub max_milestones_per_run: u32,
    #[serde(default = "default_one")]
    pub max_codex_plans: u32,
    #[serde(default = "default_one")]
    pub max_codex_reviews_per_milestone: u32,
    #[serde(default = "default_one")]
    pub max_agy_corrections: u32,
    #[serde(default = "default_four")]
    pub max_model_calls: u32,
    #[serde(default = "default_wall_timeout")]
    pub wall_clock_timeout_secs: u64,
    #[serde(default = "default_cmd_timeout")]
    pub command_timeout_secs: u64,
    #[serde(default)]
    pub max_reported_tokens: Option<u64>,
    /// Optional quota watchdog threshold (0..=100). Pauses cleanly before starting a milestone
    /// if `agy usage` reports remaining quota strictly below this percentage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_remaining_quota_pct: Option<f64>,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            max_milestones_per_run: 1,
            max_codex_plans: 1,
            max_codex_reviews_per_milestone: 1,
            max_agy_corrections: 1,
            max_model_calls: 4,
            wall_clock_timeout_secs: 600,
            command_timeout_secs: 120,
            max_reported_tokens: None,
            min_remaining_quota_pct: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexConfig {
    #[serde(default = "default_codex_bin")]
    pub bin: String,
    #[serde(default = "default_codex_model")]
    pub model: String,
    #[serde(default = "default_codex_effort")]
    pub reasoning_effort: String,
    #[serde(default = "default_codex_tier")]
    pub service_tier: String,
    #[serde(default = "default_complex_model")]
    pub complex_review_model: Option<String>,
    #[serde(default = "default_codex_sandbox")]
    pub sandbox: String,
    #[serde(default)]
    pub pass_config_overrides: bool,
    #[serde(default = "default_true")]
    pub ephemeral: bool,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            bin: default_codex_bin(),
            model: default_codex_model(),
            reasoning_effort: default_codex_effort(),
            service_tier: default_codex_tier(),
            complex_review_model: default_complex_model(),
            sandbox: default_codex_sandbox(),
            pass_config_overrides: false,
            ephemeral: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgyConfig {
    #[serde(default = "default_agy_bin")]
    pub bin: String,
    #[serde(default = "default_agy_model")]
    pub model: String,
    #[serde(default = "default_agy_effort")]
    pub effort: String,
    #[serde(default = "default_agy_high_effort")]
    pub high_effort: String,
    #[serde(default = "default_agy_mode")]
    pub mode: String,
    #[serde(default = "default_true")]
    pub sandbox: bool,
    #[serde(default = "default_true")]
    pub disable_slash_commands: bool,
    #[serde(default)]
    pub no_server: bool,
    #[serde(default)]
    pub add_worktree_dir: bool,
    /// Optional path to a reviewed session-only JSON settings file passed via `agy --settings`.
    /// Never saved globally by `agy`; `--sandbox` remains strictly enforced.
    #[serde(default)]
    pub settings_file: Option<PathBuf>,
}

impl Default for AgyConfig {
    fn default() -> Self {
        Self {
            bin: default_agy_bin(),
            model: default_agy_model(),
            effort: default_agy_effort(),
            high_effort: default_agy_high_effort(),
            mode: default_agy_mode(),
            sandbox: true,
            disable_slash_commands: true,
            no_server: false,
            add_worktree_dir: false,
            settings_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MilestoneConfig {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub instructions: String,
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub subagent_hint: Option<String>,
    /// When true, spawns one fresh isolated read-only AGY QA sub-agent to review the git diff
    /// before forwarding the evidence packet to the Lead review.
    #[serde(default)]
    pub qa_gate: bool,
    pub checks: Vec<CheckCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckCommand {
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_group: Option<String>,
    #[serde(default)]
    pub read_only: bool,
}

fn default_one() -> u32 {
    1
}
fn default_four() -> u32 {
    4
}
fn default_wall_timeout() -> u64 {
    600
}
fn default_cmd_timeout() -> u64 {
    120
}
fn default_true() -> bool {
    true
}
fn default_codex_bin() -> String {
    "codex".to_string()
}
fn default_codex_model() -> String {
    "gpt-6.1-terra".to_string()
}
fn default_codex_effort() -> String {
    "low".to_string()
}
fn default_codex_tier() -> String {
    "standard".to_string()
}
fn default_complex_model() -> Option<String> {
    Some("gpt-6.2-sol".to_string())
}
fn default_codex_sandbox() -> String {
    "read-only".to_string()
}
fn default_agy_bin() -> String {
    "agy".to_string()
}
fn default_agy_model() -> String {
    "gemini-helium".to_string()
}
fn default_agy_effort() -> String {
    "medium".to_string()
}
fn default_agy_high_effort() -> String {
    "high".to_string()
}
fn default_agy_mode() -> String {
    "accept-edits".to_string()
}
fn default_plan_mode() -> String {
    "plan".to_string()
}

/// Computes a repo-external default state directory (`XDG_STATE_HOME` / `~/.local/state` on Unix,
/// `LOCALAPPDATA` / `%USERPROFILE%\.local\state` on Windows).
pub fn default_state_dir(worktree: &Path) -> PathBuf {
    let canonical = fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    let mut hasher = DefaultHasher::new();
    canonical.hash(&mut hasher);
    let key = format!("repo-{:016x}", hasher.finish());

    crate::platform::state_base_dir().join("qtr").join(key)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, RunnerError> {
        let raw = fs::read_to_string(path).map_err(|e| {
            RunnerError::new(
                StopKind::ConfigError,
                format!("failed to read config {}: {e}", path.display()),
            )
        })?;
        let mut cfg: Config = toml::from_str(&raw).map_err(|e| {
            RunnerError::new(
                StopKind::ConfigError,
                format!("invalid TOML config {}: {e}", path.display()),
            )
        })?;
        if let Ok(val) = toml::from_str::<toml::Value>(&raw) {
            let has_lead_provider = val
                .get("engine")
                .and_then(|e| e.get("lead_provider"))
                .is_some();
            if !has_lead_provider {
                cfg.engine.set_mode(cfg.engine.mode);
            }
            let has_agy_lead_bin = val.get("agy_lead").and_then(|a| a.get("bin")).is_some();
            if !has_agy_lead_bin {
                cfg.agy_lead.bin = cfg.agy.bin.clone();
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save_toml(&self, path: &Path) -> Result<(), RunnerError> {
        self.validate()?;
        let body = toml::to_string_pretty(self).map_err(|e| {
            RunnerError::new(StopKind::IoError, format!("serialize TOML config: {e}"))
        })?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| {
                RunnerError::new(
                    StopKind::IoError,
                    format!("create parent dir {}: {e}", parent.display()),
                )
            })?;
        }
        fs::write(path, body).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("write config {}: {e}", path.display()),
            )
        })?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), RunnerError> {
        if self.expected_branch.trim().is_empty() {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "expected_branch must not be empty",
            ));
        }
        if self.budgets.max_milestones_per_run == 0 {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "budgets.max_milestones_per_run must be >= 1",
            ));
        }
        if self.budgets.max_model_calls == 0 {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "budgets.max_model_calls must be >= 1",
            ));
        }
        if self.budgets.wall_clock_timeout_secs == 0 || self.budgets.command_timeout_secs == 0 {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "timeouts must be >= 1 second",
            ));
        }
        if let Some(min_q) = self.budgets.min_remaining_quota_pct
            && !(0.0..=100.0).contains(&min_q)
        {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!("budgets.min_remaining_quota_pct must be between 0 and 100 (got {min_q})"),
            ));
        }
        if self.engine.mode == EngineMode::AgySolo && self.engine.lead_provider != LeadProvider::Agy
        {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "engine.mode='agy-solo' requires engine.lead_provider='agy'",
            ));
        }
        if self.codex.sandbox != "read-only" {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!(
                    "codex.sandbox must be 'read-only', got '{}'",
                    self.codex.sandbox
                ),
            ));
        }
        if self.agy_lead.mode != "plan" {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!(
                    "agy_lead.mode must strictly be 'plan' for read-only review isolation (got '{}')",
                    self.agy_lead.mode
                ),
            ));
        }
        if !self.agy_lead.sandbox {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "agy_lead.sandbox must be true (runner refuses to disable AGY Lead sandbox)",
            ));
        }
        if !matches!(
            self.agy_lead.effort.as_str(),
            "none" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "agy_lead.effort must be one of none|low|medium|high|xhigh|max",
            ));
        }
        if let Some(ref sf) = self.agy_lead.settings_file
            && !sf.is_file()
        {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!("agy_lead.settings_file does not exist: {}", sf.display()),
            ));
        }
        if !self.agy.sandbox {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "agy.sandbox must be true (runner refuses to disable AGY sandbox)",
            ));
        }
        if !matches!(self.agy.mode.as_str(), "accept-edits" | "plan" | "auto") {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!(
                    "agy.mode must be one of accept-edits, plan, auto (got '{}')",
                    self.agy.mode
                ),
            ));
        }
        if !matches!(
            self.agy.effort.as_str(),
            "none" | "low" | "medium" | "high" | "xhigh" | "max"
        ) || !matches!(
            self.agy.high_effort.as_str(),
            "none" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "agy effort values must be one of none|low|medium|high|xhigh|max",
            ));
        }
        if let Some(ref sf) = self.agy.settings_file
            && !sf.is_file()
        {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!("agy.settings_file does not exist: {}", sf.display()),
            ));
        }
        if self.engine.mode == EngineMode::Dual {
            validate_bin_path(&self.codex.bin, "codex.bin")?;
        }
        if self.engine.mode == EngineMode::AgySolo {
            validate_bin_path(&self.agy_lead.bin, "agy_lead.bin")?;
        }
        validate_bin_path(&self.agy.bin, "agy.bin")?;

        if self.milestones.is_empty() {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "milestones queue must contain at least one owner-approved milestone",
            ));
        }

        let mut seen_ids = HashSet::new();
        for m in &self.milestones {
            validate_milestone(m, &mut seen_ids)?;
        }
        Ok(())
    }

    pub fn find_milestone(&self, id: &str) -> Option<&MilestoneConfig> {
        self.milestones.iter().find(|m| m.id == id)
    }

    pub fn codex_review_model(&self, complex_review: bool) -> Result<String, RunnerError> {
        if complex_review {
            self.codex.complex_review_model.clone().ok_or_else(|| {
                RunnerError::new(
                    StopKind::ConfigError,
                    "--complex-review requested but codex.complex_review_model is not configured",
                )
            })
        } else {
            Ok(self.codex.model.clone())
        }
    }

    pub fn agy_effort(&self, high: bool) -> &str {
        if high {
            &self.agy.high_effort
        } else {
            &self.agy.effort
        }
    }
}

pub fn validate_milestone(
    m: &MilestoneConfig,
    seen_ids: &mut HashSet<String>,
) -> Result<(), RunnerError> {
    if !is_safe_id(&m.id) {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "invalid milestone id '{}' (use ASCII letters, digits, '-', '_', '.')",
                m.id
            ),
        ));
    }
    if !seen_ids.insert(m.id.clone()) {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("duplicate milestone id '{}'", m.id),
        ));
    }
    if m.title.trim().is_empty() || m.goal.trim().is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("milestone '{}' must have non-empty title and goal", m.id),
        ));
    }
    if m.allowed_paths.is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "milestone '{}' must specify at least one allowed_path",
                m.id
            ),
        ));
    }
    for p in &m.allowed_paths {
        validate_allowed_path(p, &m.id)?;
    }
    if m.checks.is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "milestone '{}' must specify at least one owner-approved check",
                m.id
            ),
        ));
    }
    for c in &m.checks {
        if c.name.trim().is_empty() {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!("milestone '{}' has check with empty name", m.id),
            ));
        }
        validate_bin_path(&c.program, &format!("check '{}'.program", c.name))?;
        if let Some(ref cwd) = c.cwd {
            validate_allowed_path(cwd, &m.id).map_err(|_| {
                RunnerError::new(
                    StopKind::ConfigError,
                    format!(
                        "milestone '{}' check '{}'.cwd must be a safe relative path inside worktree: '{cwd}'",
                        m.id, c.name
                    ),
                )
            })?;
        }
    }
    Ok(())
}

pub fn validate_bin_path(value: &str, field: &str) -> Result<(), RunnerError> {
    if value.trim().is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("{field} must not be empty"),
        ));
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() || c == ';' || c == '|' || c == '&' || c == '`')
    {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("{field} contains disallowed characters: '{value}'"),
        ));
    }
    Ok(())
}

pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

pub fn validate_allowed_path(raw: &str, milestone_id: &str) -> Result<(), RunnerError> {
    if raw.trim().is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("milestone '{milestone_id}' has empty allowed_path"),
        ));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("milestone '{milestone_id}' allowed_path must be relative: '{raw}'"),
        ));
    }
    if raw.contains('*') || raw.contains('?') {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "milestone '{milestone_id}' allowed_path must be an explicit file or dir prefix, not a glob: '{raw}'"
            ),
        ));
    }
    for comp in Path::new(raw).components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RunnerError::new(
                    StopKind::ConfigError,
                    format!("milestone '{milestone_id}' allowed_path escapes worktree: '{raw}'"),
                ));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}
