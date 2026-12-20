use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{
    AgyLeadConfig, CodexConfig, Config, EngineMode, GenericCliConfig, LeadProvider,
};
use crate::error::{RunnerError, StopKind};
use crate::limits::{QuotaInfo, extract_codex_rate_limit};
use crate::process::{
    ExtractedTokens, LiveIndicator, check_model_exit, extract_agy_json_payload, parse_codex_jsonl,
    run_command_live,
};
use crate::providers::{
    build_claude_lead_args, build_gemini_lead_args, extract_generic_cli_json_payload,
};
use crate::ui::{AgentRole, Ui};
use crate::workflow::build_codex_args;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadBackend {
    Codex,
    AgyPlan,
    ClaudePlan,
    GeminiPlan,
}

impl LeadBackend {
    pub fn from_engine(mode: EngineMode, provider: LeadProvider) -> Option<Self> {
        match mode {
            EngineMode::NoCodex => None,
            EngineMode::AgySolo => Some(Self::AgyPlan),
            EngineMode::Dual => Some(match provider {
                LeadProvider::Codex => Self::Codex,
                LeadProvider::Agy => Self::AgyPlan,
                LeadProvider::Claude => Self::ClaudePlan,
                LeadProvider::Gemini => Self::GeminiPlan,
            }),
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "CODEX",
            Self::AgyPlan => "AGY-LEAD",
            Self::ClaudePlan => "CLAUDE-LEAD",
            Self::GeminiPlan => "GEMINI-LEAD",
        }
    }

    #[allow(dead_code)]
    pub fn card_subtitle(self, model: &str) -> String {
        match self {
            Self::Codex => format!("LEAD · {} (READ-ONLY)", model.to_uppercase()),
            Self::AgyPlan => format!("LEAD · {} (PLAN/RO)", model.to_uppercase()),
            Self::ClaudePlan => format!("LEAD · {} (PLAN)", model.to_uppercase()),
            Self::GeminiPlan => format!("LEAD · {} (SANDBOX/RO)", model.to_uppercase()),
        }
    }

    pub fn role(self) -> AgentRole {
        match self {
            Self::Codex => AgentRole::Codex,
            Self::AgyPlan | Self::ClaudePlan | Self::GeminiPlan => AgentRole::AgyLead,
        }
    }
}

pub struct LeadRequest<'a> {
    pub role_label: &'a str,
    pub prompt: &'a str,
    pub schema_path: &'a Path,
    pub worktree: &'a Path,
    pub last_msg_path: Option<&'a Path>,
    /// Optional Lead-only conversation ID (NEVER pass a Dev conversation ID here).
    pub lead_conversation_id: Option<&'a str>,
    pub model_override: Option<&'a str>,
    /// Validated staged image paths (passed natively via `--image` to Codex).
    pub images: &'a [PathBuf],
    pub timeout: Duration,
    pub initial_activity: &'a str,
}

pub struct LeadResponse {
    pub json_payload: String,
    #[allow(dead_code)]
    pub conversation_id: Option<String>,
    pub tokens: ExtractedTokens,
    pub quota_snapshot: Option<QuotaInfo>,
    pub elapsed_ms: u128,
    pub exit_code: Option<i32>,
}

/// Pluggable read-only Technical Lead engine supporting `Codex`, `AgyPlan`, `ClaudePlan`, and `GeminiPlan`.
pub struct LeadEngine {
    pub backend: LeadBackend,
    pub codex: CodexConfig,
    pub agy_lead: AgyLeadConfig,
    pub claude: GenericCliConfig,
    pub gemini: GenericCliConfig,
}

impl LeadEngine {
    pub fn from_config(cfg: &Config) -> Option<Self> {
        let backend = LeadBackend::from_engine(cfg.engine.mode, cfg.engine.lead_provider)?;
        Some(Self {
            backend,
            codex: cfg.codex.clone(),
            agy_lead: cfg.agy_lead.clone(),
            claude: cfg.claude.clone(),
            gemini: cfg.gemini.clone(),
        })
    }

    pub fn new(backend: LeadBackend, codex: CodexConfig, agy_lead: AgyLeadConfig) -> Self {
        Self {
            backend,
            codex,
            agy_lead,
            claude: GenericCliConfig::claude_default(),
            gemini: GenericCliConfig::gemini_default(),
        }
    }

    pub fn with_generic_clis(mut self, claude: GenericCliConfig, gemini: GenericCliConfig) -> Self {
        self.claude = claude;
        self.gemini = gemini;
        self
    }

    pub fn active_model(&self, model_override: Option<&str>) -> String {
        if let Some(m) = model_override {
            return m.to_string();
        }
        match self.backend {
            LeadBackend::Codex => self.codex.model.clone(),
            LeadBackend::AgyPlan => self.agy_lead.model.clone(),
            LeadBackend::ClaudePlan => self
                .claude
                .model
                .clone()
                .unwrap_or_else(|| "claude-default".to_string()),
            LeadBackend::GeminiPlan => self
                .gemini
                .model
                .clone()
                .unwrap_or_else(|| "gemini-default".to_string()),
        }
    }

    pub fn preview_command(
        &self,
        cfg: &Config,
        worktree: &Path,
        schema_path: &Path,
        last_msg_path: &Path,
        model_override: Option<&str>,
    ) -> String {
        let model = self.active_model(model_override);
        match self.backend {
            LeadBackend::Codex => {
                let args = build_codex_args(cfg, &model, worktree, schema_path, last_msg_path);
                format!("{} {}", self.codex.bin, args.join(" "))
            }
            LeadBackend::AgyPlan => {
                let args = build_agy_lead_args(
                    &self.agy_lead,
                    &model,
                    worktree,
                    schema_path,
                    "<lead_prompt>",
                    None,
                    Duration::from_secs(cfg.budgets.command_timeout_secs),
                );
                format!("{} {}", self.agy_lead.bin, args.join(" "))
            }
            LeadBackend::ClaudePlan => {
                let args = build_claude_lead_args(self.claude.model.as_deref(), "<lead_prompt>");
                format!("{} {}", self.claude.bin, args.join(" "))
            }
            LeadBackend::GeminiPlan => {
                let args = build_gemini_lead_args(self.gemini.model.as_deref(), "<lead_prompt>");
                format!("{} {}", self.gemini.bin, args.join(" "))
            }
        }
    }

    pub fn invoke(&self, req: LeadRequest<'_>, ui: Ui) -> Result<LeadResponse, RunnerError> {
        match self.backend {
            LeadBackend::Codex => self.invoke_codex(req, ui),
            LeadBackend::AgyPlan => self.invoke_agy_lead(req, ui),
            LeadBackend::ClaudePlan => self.invoke_claude_lead(req, ui),
            LeadBackend::GeminiPlan => self.invoke_gemini_lead(req, ui),
        }
    }

    fn invoke_codex(&self, req: LeadRequest<'_>, ui: Ui) -> Result<LeadResponse, RunnerError> {
        let model = self.active_model(req.model_override);
        let fallback_last = req
            .schema_path
            .parent()
            .unwrap_or(req.worktree)
            .join(format!("codex-{}.last.json", crate::state::make_run_id()));
        let last_msg_path = req.last_msg_path.unwrap_or(fallback_last.as_path());

        let tmp_cfg = Config {
            worktree_path: req.worktree.to_path_buf(),
            expected_branch: "main".to_string(),
            state_dir: last_msg_path.parent().unwrap_or(req.worktree).to_path_buf(),
            allow_local_commit: false,
            engine: Default::default(),
            budgets: Default::default(),
            codex: self.codex.clone(),
            agy_lead: self.agy_lead.clone(),
            agy: Default::default(),
            claude: self.claude.clone(),
            gemini: self.gemini.clone(),
            milestones: Vec::new(),
        };
        let mut args = build_codex_args(
            &tmp_cfg,
            &model,
            req.worktree,
            req.schema_path,
            last_msg_path,
        );
        for img in req.images {
            args.push("--image".to_string());
            args.push(img.display().to_string());
        }

        let out = run_command_live(
            &self.codex.bin,
            &args,
            req.worktree,
            Some(req.prompt),
            req.timeout,
            LiveIndicator {
                ui,
                role: AgentRole::Codex,
                model,
                initial_activity: req.initial_activity.to_string(),
            },
        )?;
        let (jsonl_msg, tokens) = parse_codex_jsonl(&out.stdout);
        let quota_snapshot = extract_codex_rate_limit(&out.stdout);
        let file_msg = fs::read_to_string(last_msg_path).ok();
        let _ = fs::remove_file(last_msg_path);
        check_model_exit(req.role_label, &out)?;

        let json_payload = file_msg
            .filter(|s| !s.trim().is_empty())
            .or(jsonl_msg)
            .ok_or_else(|| {
                RunnerError::new(
                    StopKind::InvalidModelOutput,
                    format!("{} exited 0 without structured output", req.role_label),
                )
            })?;

        Ok(LeadResponse {
            json_payload,
            conversation_id: None,
            tokens,
            quota_snapshot,
            elapsed_ms: out.elapsed.as_millis(),
            exit_code: out.exit_code,
        })
    }

    fn invoke_agy_lead(&self, req: LeadRequest<'_>, ui: Ui) -> Result<LeadResponse, RunnerError> {
        // Hard runtime invariant: AGY Lead MUST stay read-only (`--mode plan --sandbox`).
        if self.agy_lead.mode != "plan" || !self.agy_lead.sandbox {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "AGY Lead refused to run without mode='plan' and sandbox=true",
            ));
        }

        let model = self.active_model(req.model_override);
        let mut args = build_agy_lead_args(
            &self.agy_lead,
            &model,
            req.worktree,
            req.schema_path,
            req.prompt,
            req.lead_conversation_id,
            req.timeout,
        );
        // Allow sandboxed AGY Lead read-only access to the staged `<state_dir>/attachments/` dir.
        let mut added_dirs = std::collections::BTreeSet::new();
        for img in req.images {
            if let Some(parent) = img.parent()
                && added_dirs.insert(parent.to_path_buf())
            {
                let p_str = parent.display().to_string();
                if let Some(pos) = args.iter().position(|a| a.starts_with("--print=")) {
                    args.insert(pos, p_str);
                    args.insert(pos, "--add-dir".to_string());
                } else {
                    args.push("--add-dir".to_string());
                    args.push(p_str);
                }
            }
        }

        let out = run_command_live(
            &self.agy_lead.bin,
            &args,
            req.worktree,
            None,
            req.timeout,
            LiveIndicator {
                ui,
                role: AgentRole::AgyLead,
                model,
                initial_activity: req.initial_activity.to_string(),
            },
        )?;
        check_model_exit(req.role_label, &out)?;

        let parsed = extract_agy_json_payload(&out.stdout).map_err(|e| {
            if e.kind == StopKind::PermissionDenied {
                RunnerError::new(
                    StopKind::PermissionDenied,
                    format!(
                        "{}. AGY Lead runs strictly in --mode plan --sandbox. Use a reviewed read-only `agy_lead.settings_file` if read_file access is needed.",
                        e.message
                    ),
                )
            } else {
                e
            }
        })?;

        Ok(LeadResponse {
            json_payload: parsed.json,
            conversation_id: parsed.conversation_id,
            tokens: parsed.tokens,
            quota_snapshot: None,
            elapsed_ms: out.elapsed.as_millis(),
            exit_code: out.exit_code,
        })
    }

    fn invoke_claude_lead(
        &self,
        req: LeadRequest<'_>,
        ui: Ui,
    ) -> Result<LeadResponse, RunnerError> {
        let model_opt = req.model_override.or(self.claude.model.as_deref());
        let args = build_claude_lead_args(model_opt, req.prompt);
        let out = run_command_live(
            &self.claude.bin,
            &args,
            req.worktree,
            None,
            req.timeout,
            LiveIndicator {
                ui,
                role: AgentRole::AgyLead,
                model: model_opt.unwrap_or("claude-default").to_string(),
                initial_activity: req.initial_activity.to_string(),
            },
        )?;
        check_model_exit(req.role_label, &out)?;
        let parsed = extract_generic_cli_json_payload(&out.stdout, "Claude Code")?;
        Ok(LeadResponse {
            json_payload: parsed.json,
            conversation_id: parsed.conversation_id,
            tokens: parsed.tokens,
            quota_snapshot: None,
            elapsed_ms: out.elapsed.as_millis(),
            exit_code: out.exit_code,
        })
    }

    fn invoke_gemini_lead(
        &self,
        req: LeadRequest<'_>,
        ui: Ui,
    ) -> Result<LeadResponse, RunnerError> {
        let model_opt = req.model_override.or(self.gemini.model.as_deref());
        let args = build_gemini_lead_args(model_opt, req.prompt);
        let out = run_command_live(
            &self.gemini.bin,
            &args,
            req.worktree,
            None,
            req.timeout,
            LiveIndicator {
                ui,
                role: AgentRole::AgyLead,
                model: model_opt.unwrap_or("gemini-default").to_string(),
                initial_activity: req.initial_activity.to_string(),
            },
        )?;
        check_model_exit(req.role_label, &out)?;
        let parsed = extract_generic_cli_json_payload(&out.stdout, "Gemini CLI")?;
        Ok(LeadResponse {
            json_payload: parsed.json,
            conversation_id: parsed.conversation_id,
            tokens: parsed.tokens,
            quota_snapshot: None,
            elapsed_ms: out.elapsed.as_millis(),
            exit_code: out.exit_code,
        })
    }
}

/// Builds argv for the strictly read-only AGY Lead (`--mode plan --sandbox`).
/// Never passes `--dangerously-*` flags and never reuses the developer's `agy.settings_file`.
pub fn build_agy_lead_args(
    cfg: &AgyLeadConfig,
    model: &str,
    worktree: &Path,
    schema_path: &Path,
    prompt: &str,
    lead_conversation_id: Option<&str>,
    _timeout: Duration,
) -> Vec<String> {
    let mut args = vec![
        "--print".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--json-schema".to_string(),
        schema_path.display().to_string(),
        "--model".to_string(),
        model.to_string(),
        "--effort".to_string(),
        cfg.effort.clone(),
        "--mode".to_string(),
        "plan".to_string(),
        "--sandbox".to_string(),
        // Disable AGY's hard wall-clock print timeout; QTR's activity-based idle watchdog handles real hangs.
        "--print-timeout".to_string(),
        "0s".to_string(),
    ];
    if let Some(cid) = lead_conversation_id
        && !cid.trim().is_empty()
    {
        args.push("--conversation".to_string());
        args.push(cid.trim().to_string());
    }
    if cfg.disable_slash_commands {
        args.push("--disable-slash-commands".to_string());
    }
    if cfg.no_server {
        args.push("--no-server".to_string());
    }
    if cfg.add_worktree_dir {
        args.push("--add-dir".to_string());
        args.push(worktree.display().to_string());
    }
    if let Some(ref sf) = cfg.settings_file {
        args.push("--settings".to_string());
        args.push(sf.display().to_string());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_lead_args_enforce_plan_and_sandbox() {
        let cfg = AgyLeadConfig {
            mode: "auto".to_string(), // even if tampered, builder emits plan!
            ..AgyLeadConfig::default()
        };
        let args = build_agy_lead_args(
            &cfg,
            "gemini-neon",
            Path::new("/tmp/repo"),
            Path::new("/tmp/schema.json"),
            "review this",
            None,
            Duration::from_secs(60),
        );
        let mode_idx = args.iter().position(|a| a == "--mode").unwrap();
        assert_eq!(args[mode_idx + 1], "plan");
        assert!(args.iter().any(|a| a == "--sandbox"));
        assert!(!args.iter().any(|a| a.contains("dangerously")));
        assert!(!args.iter().any(|a| a == "--conversation"));
        let timeout_idx = args.iter().position(|a| a == "--print-timeout").unwrap();
        assert_eq!(args[timeout_idx + 1], "0s");
    }

    #[test]
    fn codex_args_skip_git_repo_check_outside_git_repo() {
        let dir = std::env::temp_dir().join(format!("qtr-non-git-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg: Config = toml::from_str(
            r#"
worktree_path = "/tmp/non-git"
expected_branch = "main"
state_dir = "/tmp/non-git-state"
milestones = []
"#,
        )
        .unwrap();
        let args = build_codex_args(
            &cfg,
            "gpt-5",
            &dir,
            Path::new("/tmp/schema.json"),
            Path::new("/tmp/last.json"),
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(args.iter().any(|a| a == "--skip-git-repo-check"));
    }
}
