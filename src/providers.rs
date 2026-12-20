use serde_json::Value;

use crate::config::{DevProvider, LeadProvider};
use crate::error::{RunnerError, StopKind};
use crate::process::{CliProbe, ExtractedTokens, probe_cli_version};
use crate::sanitize::sanitize_and_truncate;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliKind {
    Agy,
    Codex,
    Claude,
    Gemini,
}

impl CliKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Agy => "AGY",
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Gemini => "Gemini CLI",
        }
    }

    pub fn can_lead(self) -> bool {
        true
    }

    pub fn can_dev(self) -> bool {
        !matches!(self, Self::Codex)
    }

    pub fn capabilities_note(self) -> &'static str {
        match self {
            Self::Agy => "Lead (plan/RO) · Dev (sandbox) · Sub-agents · Live Quota",
            Self::Codex => "Read-only Lead · Architecture & Evidence Review",
            Self::Claude => "Lead (plan mode) · Dev (acceptEdits) · Adapter",
            Self::Gemini => "Lead (sandboxed RO) · Dev (sandbox) · Adapter",
        }
    }

    pub fn to_lead_provider(self) -> LeadProvider {
        match self {
            Self::Agy => LeadProvider::Agy,
            Self::Codex => LeadProvider::Codex,
            Self::Claude => LeadProvider::Claude,
            Self::Gemini => LeadProvider::Gemini,
        }
    }

    pub fn to_dev_provider(self) -> Option<DevProvider> {
        match self {
            Self::Agy => Some(DevProvider::Agy),
            Self::Claude => Some(DevProvider::Claude),
            Self::Gemini => Some(DevProvider::Gemini),
            Self::Codex => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedCli {
    pub kind: CliKind,
    #[allow(dead_code)]
    pub bin: String,
    pub available: bool,
    pub version: Option<String>,
    pub detail: Option<String>,
}

impl DetectedCli {
    pub fn to_cli_probe(&self) -> CliProbe {
        CliProbe {
            available: self.available,
            version: self.version.clone(),
            detail: self.detail.clone(),
        }
    }
}

/// Scans installed AI CLIs (`agy`, `codex`, `claude`, `gemini`) in parallel via read-only `--version` probes.
/// Never invokes model inference or mutates state.
pub fn discover_installed_clis(
    codex_bin: &str,
    agy_bin: &str,
    claude_bin: &str,
    gemini_bin: &str,
) -> Vec<DetectedCli> {
    let targets = [
        (CliKind::Agy, agy_bin),
        (CliKind::Codex, codex_bin),
        (CliKind::Claude, claude_bin),
        (CliKind::Gemini, gemini_bin),
    ];
    std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .into_iter()
            .map(|(kind, bin)| {
                s.spawn(move || {
                    let probe = probe_cli_version(bin);
                    DetectedCli {
                        kind,
                        bin: bin.to_string(),
                        available: probe.available,
                        version: probe.version,
                        detail: probe.detail,
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

/// Builds strict read-only plan-mode argv for Claude Code (`claude`).
/// Never passes `--dangerously-skip-permissions`.
pub fn build_claude_lead_args(model: Option<&str>, prompt: &str) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--permission-mode".to_string(),
        "plan".to_string(),
    ];
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args
}

/// Builds bounded edit-mode argv for Claude Code (`claude`) Developer runs.
/// Preserves approval boundaries (`--permission-mode acceptEdits`); never skips permissions.
pub fn build_claude_dev_args(
    model: Option<&str>,
    prompt: &str,
    conversation_id: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--permission-mode".to_string(),
        "acceptEdits".to_string(),
    ];
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if let Some(cid) = conversation_id.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--resume".to_string());
        args.push(cid.to_string());
    }
    args
}

/// Builds sandboxed read-only Lead argv for Gemini CLI (`gemini`).
/// Never passes `--yolo` or bypass flags.
pub fn build_gemini_lead_args(model: Option<&str>, prompt: &str) -> Vec<String> {
    let ro_prompt = format!(
        "STRICT READ-ONLY PLAN MODE: Do NOT edit files, do NOT run shell/Bash commands, return ONLY the requested JSON.\n\n{prompt}"
    );
    let mut args = vec![
        "-p".to_string(),
        ro_prompt,
        "--output-format".to_string(),
        "json".to_string(),
        "--sandbox".to_string(),
    ];
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args
}

/// Builds sandboxed Developer argv for Gemini CLI (`gemini`).
/// Preserves `--sandbox`; never passes `--yolo`.
pub fn build_gemini_dev_args(model: Option<&str>, prompt: &str) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--sandbox".to_string(),
    ];
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args
}

#[derive(Debug, Clone)]
pub struct GenericCliPayload {
    pub json: String,
    pub tokens: ExtractedTokens,
    pub conversation_id: Option<String>,
}

/// Extracts structured JSON payload, optional session/conversation ID, and reported tokens
/// from Claude Code / Gemini CLI `--output-format json` envelopes.
pub fn extract_generic_cli_json_payload(
    stdout: &str,
    provider_name: &str,
) -> Result<GenericCliPayload, RunnerError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("{provider_name} returned empty stdout"),
        ));
    }

    let val: Value = serde_json::from_str(trimmed).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("{provider_name} stdout is not valid JSON: {e}"),
        )
    })?;

    let mut tokens = ExtractedTokens::default();
    if let Some(usage) = val.get("usage").or_else(|| val.get("stats")) {
        tokens.input = usage
            .get("input_tokens")
            .or_else(|| usage.get("prompt_tokens"))
            .and_then(Value::as_u64);
        tokens.output = usage
            .get("output_tokens")
            .or_else(|| usage.get("completion_tokens"))
            .and_then(Value::as_u64);
        tokens.total = usage
            .get("total_tokens")
            .and_then(Value::as_u64)
            .or_else(|| match (tokens.input, tokens.output) {
                (Some(i), Some(o)) => Some(i + o),
                _ => None,
            });
    }

    let conversation_id = val
        .get("session_id")
        .or_else(|| val.get("conversation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if val.get("is_error").and_then(Value::as_bool) == Some(true) {
        let msg = val
            .get("result")
            .or_else(|| val.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("provider returned error");
        return Err(RunnerError::new(
            StopKind::ModelFailed,
            format!("{provider_name} error: {}", sanitize_and_truncate(msg, 240)),
        ));
    }

    for key in ["structured_output", "result", "response", "text", "content"] {
        if let Some(field) = val.get(key) {
            if let Some(s) = field.as_str()
                && !s.trim().is_empty()
            {
                return Ok(GenericCliPayload {
                    json: s.to_string(),
                    tokens,
                    conversation_id,
                });
            }
            if field.is_object() {
                return Ok(GenericCliPayload {
                    json: field.to_string(),
                    tokens,
                    conversation_id,
                });
            }
        }
    }

    if val.is_object() {
        return Ok(GenericCliPayload {
            json: val.to_string(),
            tokens,
            conversation_id,
        });
    }

    Err(RunnerError::new(
        StopKind::InvalidModelOutput,
        format!("{provider_name} returned unrecognized JSON envelope"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_and_gemini_args_never_pass_bypass_flags() {
        let cl_lead = build_claude_lead_args(Some("claude-sonnet-4"), "plan");
        assert!(cl_lead.contains(&"--permission-mode".to_string()));
        assert!(cl_lead.contains(&"plan".to_string()));
        assert!(!cl_lead.iter().any(|a| a.contains("dangerously")));

        let cl_dev = build_claude_dev_args(None, "code", Some("sess-1"));
        assert!(cl_dev.contains(&"acceptEdits".to_string()));
        assert!(cl_dev.contains(&"--resume".to_string()));
        assert!(!cl_dev.iter().any(|a| a.contains("dangerously")));

        let gm_lead = build_gemini_lead_args(Some("gemini-2.5-pro"), "review");
        assert!(gm_lead.contains(&"--sandbox".to_string()));
        assert!(!gm_lead.iter().any(|a| a.contains("yolo")));

        let gm_dev = build_gemini_dev_args(None, "code");
        assert!(gm_dev.contains(&"--sandbox".to_string()));
        assert!(!gm_dev.iter().any(|a| a.contains("yolo")));
    }

    #[test]
    fn extract_generic_cli_json_handles_claude_and_gemini_envelopes() {
        let claude_env = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"cl-42","result":"```json\n{\"milestone_id\":\"M01\",\"rationale\":\"go\"}\n```","usage":{"input_tokens":50,"output_tokens":20}}"#;
        let parsed = extract_generic_cli_json_payload(claude_env, "Claude Code").unwrap();
        assert_eq!(parsed.conversation_id.as_deref(), Some("cl-42"));
        assert_eq!(parsed.tokens.total, Some(70));
        assert!(parsed.json.contains("M01"));

        let gemini_env = r#"{"response":"{\"decision\":\"ACCEPT\",\"milestone_id\":\"M01\",\"summary\":\"ok\"}","stats":{"prompt_tokens":30,"completion_tokens":15}}"#;
        let parsed2 = extract_generic_cli_json_payload(gemini_env, "Gemini CLI").unwrap();
        assert_eq!(parsed2.tokens.total, Some(45));
        assert!(parsed2.json.contains("ACCEPT"));
    }
}
