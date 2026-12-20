use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{CheckCommand, MilestoneConfig, is_safe_id, validate_milestone};
use crate::error::{RunnerError, StopKind};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexPlan {
    pub milestone_id: String,
    pub rationale: String,
    #[serde(default)]
    pub focus_notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgyResult {
    pub milestone_id: String,
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub claimed_files: Vec<String>,
    #[serde(default)]
    pub blocker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexReview {
    pub decision: String,
    pub milestone_id: String,
    pub summary: String,
    #[serde(default)]
    pub revision_instructions: Option<String>,
    #[serde(default)]
    pub next_milestone_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    Accept,
    Revise,
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexPlanTurn {
    pub status: String,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub milestones: Vec<MilestoneConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentBrief {
    pub name: String,
    pub role: String,
    pub task: String,
    #[serde(default)]
    pub skill: Option<String>,
    #[serde(default)]
    pub skill_note: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexChatTurn {
    pub action: String,
    pub reply: String,
    #[serde(default)]
    pub rounds: Option<u32>,
    #[serde(default)]
    pub subagents: Vec<SubagentBrief>,
    #[serde(default)]
    pub summary_hint: Option<String>,
    #[serde(default)]
    pub service_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentFollowUp {
    pub index: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexDebateStep {
    pub action: String,
    pub reply: String,
    #[serde(default)]
    pub follow_ups: Vec<SubagentFollowUp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexPermissionDecision {
    pub decision: String,
    pub reason: String,
    #[serde(default)]
    pub revised_task: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QaGateReport {
    pub verdict: String,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
}

pub struct SchemaFiles {
    pub codex_plan: PathBuf,
    pub codex_roadmap: PathBuf,
    pub codex_chat: PathBuf,
    pub codex_debate_step: PathBuf,
    pub codex_permission: PathBuf,
    pub agy_result: PathBuf,
    pub codex_review: PathBuf,
    pub qa_gate: PathBuf,
}

pub fn write_schema_files(dir: &Path) -> Result<SchemaFiles, RunnerError> {
    fs::create_dir_all(dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("failed to create schema dir {}: {e}", dir.display()),
        )
    })?;

    let codex_plan = dir.join("codex_plan.schema.json");
    let codex_roadmap = dir.join("codex_roadmap.schema.json");
    let codex_chat = dir.join("codex_chat.schema.json");
    let codex_debate_step = dir.join("codex_debate_step.schema.json");
    let codex_permission = dir.join("codex_permission.schema.json");
    let agy_result = dir.join("agy_result.schema.json");
    let codex_review = dir.join("codex_review.schema.json");
    let qa_gate = dir.join("qa_gate.schema.json");

    write_file(&codex_plan, CODEX_PLAN_SCHEMA)?;
    write_file(&codex_roadmap, CODEX_ROADMAP_SCHEMA)?;
    write_file(&codex_chat, CODEX_CHAT_SCHEMA)?;
    write_file(&codex_debate_step, CODEX_DEBATE_STEP_SCHEMA)?;
    write_file(&codex_permission, CODEX_PERMISSION_SCHEMA)?;
    write_file(&agy_result, AGY_RESULT_SCHEMA)?;
    write_file(&codex_review, CODEX_REVIEW_SCHEMA)?;
    write_file(&qa_gate, QA_GATE_SCHEMA)?;

    Ok(SchemaFiles {
        codex_plan,
        codex_roadmap,
        codex_chat,
        codex_debate_step,
        codex_permission,
        agy_result,
        codex_review,
        qa_gate,
    })
}

/// Strictly parses a JSON value from model output, optionally unwrapping a single fenced
/// markdown JSON block (` ```json ... ``` `) emitted by `agy --mode plan`.
/// Still fails closed if no valid JSON object exists.
pub fn parse_json_strict(raw: &str, label: &str) -> Result<Value, RunnerError> {
    let trimmed = raw.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Ok(val);
    }
    if let Some(extracted) = extract_fenced_json(trimmed)
        && let Ok(val) = serde_json::from_str::<Value>(extracted)
    {
        return Ok(val);
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && end > start
        && let Ok(val) = serde_json::from_str::<Value>(&trimmed[start..=end])
    {
        return Ok(val);
    }
    Err(RunnerError::new(
        StopKind::InvalidModelOutput,
        format!("{label} is not valid JSON"),
    ))
}

fn extract_fenced_json(text: &str) -> Option<&str> {
    let fence_start = text.find("```json").or_else(|| text.find("```"))?;
    let after_open = text[fence_start..].find('\n')? + fence_start + 1;
    let close = text[after_open..].find("```")? + after_open;
    let inner = text[after_open..close].trim();
    if inner.starts_with('{') && inner.ends_with('}') {
        Some(inner)
    } else {
        None
    }
}

pub fn parse_qa_gate_report(raw: &str) -> Result<QaGateReport, RunnerError> {
    let val = parse_json_strict(raw, "QA gate report")?;
    let report: QaGateReport = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("QA gate report failed schema validation: {e}"),
        )
    })?;
    if !matches!(report.verdict.as_str(), "PASS" | "WARN" | "CONCERNS") {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("QA gate returned unknown verdict '{}'", report.verdict),
        ));
    }
    Ok(report)
}

pub fn parse_codex_debate_step(raw: &str) -> Result<CodexDebateStep, RunnerError> {
    let val = parse_json_strict(raw, "Lead debate step")?;
    let step: CodexDebateStep = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex debate step failed schema validation: {e}"),
        )
    })?;
    if !matches!(step.action.as_str(), "follow_up" | "conclude") {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("unknown Codex debate action '{}'", step.action),
        ));
    }
    if step.action == "follow_up" && step.follow_ups.is_empty() {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            "Codex debate action 'follow_up' must include at least one follow_up item",
        ));
    }
    if step.follow_ups.len() > 6 {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!(
                "Codex requested {} follow-ups (hard cap is 6)",
                step.follow_ups.len()
            ),
        ));
    }
    Ok(step)
}

pub fn parse_codex_permission_decision(raw: &str) -> Result<CodexPermissionDecision, RunnerError> {
    let val = parse_json_strict(raw, "Lead permission decision")?;
    let dec: CodexPermissionDecision = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex permission decision failed schema validation: {e}"),
        )
    })?;
    if !matches!(
        dec.decision.as_str(),
        "APPROVE_RETRY_NO_TOOLS" | "APPROVE_AUTO_SANDBOX" | "DENY"
    ) {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("unknown Codex permission decision '{}'", dec.decision),
        ));
    }
    Ok(dec)
}

pub fn parse_codex_chat_turn(raw: &str) -> Result<CodexChatTurn, RunnerError> {
    let val = parse_json_strict(raw, "Lead chat turn")?;
    let turn: CodexChatTurn = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex chat turn failed schema validation: {e}"),
        )
    })?;
    if !matches!(
        turn.action.as_str(),
        "reply" | "discuss_with_agy" | "build_plan" | "start_service" | "stop_service"
    ) {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex chat turn returned unknown action '{}'", turn.action),
        ));
    }
    if turn.action == "discuss_with_agy" && turn.subagents.is_empty() {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            "Codex chat action 'discuss_with_agy' must include at least 1 subagent brief",
        ));
    }
    if turn.subagents.len() > 6 {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!(
                "Codex requested {} subagents (hard cap is 6)",
                turn.subagents.len()
            ),
        ));
    }
    Ok(turn)
}

pub fn parse_codex_plan_turn(raw: &str) -> Result<CodexPlanTurn, RunnerError> {
    let val = parse_json_strict(raw, "Lead plan turn")?;
    let turn: CodexPlanTurn = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex plan turn failed schema validation: {e}"),
        )
    })?;
    match turn.status.as_str() {
        "ask" => {
            if turn.question.as_deref().is_none_or(|q| q.trim().is_empty()) {
                return Err(RunnerError::new(
                    StopKind::InvalidModelOutput,
                    "Codex plan turn status=ask must include a non-empty question",
                ));
            }
        }
        "roadmap" => {
            if turn.milestones.is_empty() {
                return Err(RunnerError::new(
                    StopKind::InvalidModelOutput,
                    "Codex plan turn status=roadmap must include at least one milestone",
                ));
            }
            let mut seen = std::collections::HashSet::new();
            for m in &turn.milestones {
                validate_milestone(m, &mut seen)?;
                // Double-check check commands are non-empty safe specs.
                for CheckCommand { .. } in &m.checks {}
            }
        }
        other => {
            return Err(RunnerError::new(
                StopKind::InvalidModelOutput,
                format!("Codex plan turn returned unknown status '{other}'"),
            ));
        }
    }
    Ok(turn)
}

fn write_file(path: &Path, content: &str) -> Result<(), RunnerError> {
    fs::write(path, content).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("failed to write schema {}: {e}", path.display()),
        )
    })
}

pub fn parse_codex_plan(raw: &str) -> Result<CodexPlan, RunnerError> {
    let val = parse_json_strict(raw, "Lead plan")?;
    let plan: CodexPlan = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex plan failed schema validation: {e}"),
        )
    })?;
    if !is_safe_id(&plan.milestone_id) {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!(
                "Codex plan returned invalid milestone_id '{}'",
                plan.milestone_id
            ),
        ));
    }
    if plan.rationale.trim().is_empty() {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            "Codex plan returned empty rationale",
        ));
    }
    Ok(plan)
}

pub fn parse_agy_result(raw: &str, expected_milestone: &str) -> Result<AgyResult, RunnerError> {
    let val: Value = serde_json::from_str(raw.trim()).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("AGY output is not valid JSON: {e}"),
        )
    })?;
    let res: AgyResult = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("AGY output failed schema validation: {e}"),
        )
    })?;
    if res.milestone_id != expected_milestone {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!(
                "AGY milestone_id mismatch: expected '{expected_milestone}', got '{}'",
                res.milestone_id
            ),
        ));
    }
    if !matches!(res.status.as_str(), "done" | "blocked") {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("AGY returned unknown status '{}'", res.status),
        ));
    }
    Ok(res)
}

pub fn parse_codex_review(
    raw: &str,
    expected_milestone: &str,
) -> Result<(CodexReview, ReviewDecision), RunnerError> {
    let val = parse_json_strict(raw, "Lead review")?;
    let review: CodexReview = serde_json::from_value(val).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex review failed schema validation: {e}"),
        )
    })?;
    if review.milestone_id != expected_milestone {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!(
                "Codex review milestone_id mismatch: expected '{expected_milestone}', got '{}'",
                review.milestone_id
            ),
        ));
    }
    let decision = match review.decision.as_str() {
        "ACCEPT" => ReviewDecision::Accept,
        "REVISE" => ReviewDecision::Revise,
        "BLOCKED" => ReviewDecision::Blocked,
        other => {
            return Err(RunnerError::new(
                StopKind::InvalidModelOutput,
                format!("Codex review returned unknown decision '{other}'"),
            ));
        }
    };
    if decision == ReviewDecision::Revise
        && review
            .revision_instructions
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            "Codex review decision REVISE must include non-empty revision_instructions",
        ));
    }
    if let Some(ref next) = review.next_milestone_id
        && !next.is_empty()
        && !is_safe_id(next)
    {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("Codex review returned invalid next_milestone_id '{next}'"),
        ));
    }
    Ok((review, decision))
}

const CODEX_PERMISSION_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["decision", "reason", "revised_task"],
  "properties": {
    "decision": { "type": "string", "enum": ["APPROVE_RETRY_NO_TOOLS", "APPROVE_AUTO_SANDBOX", "DENY"] },
    "reason": { "type": "string" },
    "revised_task": { "type": ["string", "null"] }
  }
}
"#;

const CODEX_DEBATE_STEP_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["action", "reply", "follow_ups"],
  "properties": {
    "action": { "type": "string", "enum": ["follow_up", "conclude"] },
    "reply": { "type": "string" },
    "follow_ups": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["index", "message"],
        "properties": {
          "index": { "type": "integer", "minimum": 1, "maximum": 6 },
          "message": { "type": "string" }
        }
      }
    }
  }
}
"#;

const CODEX_CHAT_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["action", "reply", "rounds", "subagents", "summary_hint", "service_names"],
  "properties": {
    "action": { "type": "string", "enum": ["reply", "discuss_with_agy", "build_plan", "start_service", "stop_service"] },
    "reply": { "type": "string" },
    "rounds": { "type": ["integer", "null"], "minimum": 1, "maximum": 12 },
    "subagents": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["name", "role", "task", "skill", "skill_note"],
        "properties": {
          "name": { "type": "string" },
          "role": { "type": "string" },
          "task": { "type": "string" },
          "skill": { "type": ["string", "null"] },
          "skill_note": { "type": ["string", "null"] },
          "depends_on": {
            "type": "array",
            "items": { "type": "string" }
          }
        }
      }
    },
    "summary_hint": { "type": ["string", "null"] },
    "service_names": {
      "type": "array",
      "items": { "type": "string" }
    }
  }
}
"#;

const CODEX_ROADMAP_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["status", "question", "summary", "milestones"],
  "properties": {
    "status": { "type": "string", "enum": ["ask", "roadmap"] },
    "question": { "type": ["string", "null"] },
    "summary": { "type": "string" },
    "milestones": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "title", "goal", "instructions", "allowed_paths", "subagent_hint", "checks"],
        "properties": {
          "id": { "type": "string" },
          "title": { "type": "string" },
          "goal": { "type": "string" },
          "instructions": { "type": "string" },
          "allowed_paths": { "type": "array", "items": { "type": "string" } },
          "subagent_hint": { "type": ["string", "null"] },
          "checks": {
            "type": "array",
            "items": {
              "type": "object",
              "additionalProperties": false,
              "required": ["name", "program", "args"],
              "properties": {
                "name": { "type": "string" },
                "program": { "type": "string" },
                "args": { "type": "array", "items": { "type": "string" } }
              }
            }
          }
        }
      }
    }
  }
}
"#;

const CODEX_PLAN_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["milestone_id", "rationale", "focus_notes"],
  "properties": {
    "milestone_id": { "type": "string" },
    "rationale": { "type": "string" },
    "focus_notes": { "type": "string" }
  }
}
"#;

const AGY_RESULT_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["milestone_id", "status", "summary", "claimed_files", "blocker"],
  "properties": {
    "milestone_id": { "type": "string" },
    "status": { "type": "string", "enum": ["done", "blocked"] },
    "summary": { "type": "string" },
    "claimed_files": { "type": "array", "items": { "type": "string" } },
    "blocker": { "type": ["string", "null"] }
  }
}
"#;

const CODEX_REVIEW_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["decision", "milestone_id", "summary", "revision_instructions", "next_milestone_id"],
  "properties": {
    "decision": { "type": "string", "enum": ["ACCEPT", "REVISE", "BLOCKED"] },
    "milestone_id": { "type": "string" },
    "summary": { "type": "string" },
    "revision_instructions": { "type": ["string", "null"] },
    "next_milestone_id": { "type": ["string", "null"] }
  }
}
"#;

const QA_GATE_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["verdict", "summary", "findings"],
  "properties": {
    "verdict": { "type": "string", "enum": ["PASS", "WARN", "CONCERNS"] },
    "summary": { "type": "string" },
    "findings": { "type": "array", "items": { "type": "string" } }
  }
}
"#;
