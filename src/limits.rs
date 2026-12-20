use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::process::run_command_bounded;
use crate::sanitize::sanitize_and_truncate;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub group: String,
    pub window: String,
    pub name: String,
    pub remaining_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuotaInfo {
    pub source: String,
    pub label: Option<String>,
    pub used_percent: Option<f64>,
    pub remaining_percent: Option<f64>,
    pub used: Option<u64>,
    pub limit: Option<u64>,
    pub reset_at: Option<String>,
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<QuotaBucket>,
}

impl QuotaInfo {
    pub fn unavailable(source: &str, note: impl Into<String>) -> Self {
        Self {
            source: source.to_string(),
            note: Some(note.into()),
            ..Self::default()
        }
    }

    pub fn effective_used_percent(&self) -> Option<f64> {
        if let Some(p) = self.used_percent {
            return Some(p.clamp(0.0, 100.0));
        }
        if let Some(r) = self.remaining_percent {
            return Some((100.0 - r).clamp(0.0, 100.0));
        }
        if let (Some(u), Some(l)) = (self.used, self.limit)
            && l > 0
        {
            return Some(((u as f64 / l as f64) * 100.0).clamp(0.0, 100.0));
        }
        None
    }

    pub fn effective_remaining_percent(&self) -> Option<f64> {
        if let Some(r) = self.remaining_percent {
            return Some(r.clamp(0.0, 100.0));
        }
        self.effective_used_percent()
            .map(|u| (100.0 - u).clamp(0.0, 100.0))
    }

    /// Returns `true` when reported remaining quota is strictly below `min_remaining_pct`.
    /// Unknown/unreported quota never triggers a false block.
    pub fn is_below_min_remaining(&self, min_remaining_pct: f64) -> bool {
        self.effective_remaining_percent()
            .is_some_and(|rem| rem < min_remaining_pct)
    }
}

/// Calls `agy usage --output-format json` once with a bounded timeout.
/// Never throws on unfamiliar JSON schemas; degrades cleanly to a sanitized note.
pub fn fetch_agy_quota(agy_bin: &str, cwd: &Path, timeout: Duration) -> QuotaInfo {
    let args = vec![
        "usage".to_string(),
        "--output-format".to_string(),
        "json".to_string(),
    ];
    let out = match run_command_bounded(agy_bin, &args, cwd, None, timeout) {
        Ok(o) => o,
        Err(e) => {
            return QuotaInfo::unavailable("agy usage", format!("unavailable: {}", e.message));
        }
    };
    if out.exit_code != Some(0) {
        let err = sanitize_and_truncate(
            if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            },
            120,
        );
        return QuotaInfo::unavailable(
            "agy usage",
            format!("exit {:?}: {}", out.exit_code, err.trim()),
        );
    }
    parse_agy_usage_json(&out.stdout)
}

pub fn parse_agy_usage_json(stdout: &str) -> QuotaInfo {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return QuotaInfo::unavailable("agy usage", "empty response");
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return QuotaInfo::unavailable("agy usage", sanitize_and_truncate(trimmed, 120));
    };

    if let Some(q) = extract_quota_from_value(&val, "agy usage") {
        return q;
    }

    if let Some(desc) = val
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("description"))
        .and_then(Value::as_str)
    {
        return QuotaInfo::unavailable("agy usage", sanitize_and_truncate(desc, 120));
    }

    QuotaInfo::unavailable("agy usage", sanitize_and_truncate(&val.to_string(), 120))
}

/// Scans Codex `--json` JSONL output for optional `rate_limits` / `quota` telemetry.
pub fn extract_codex_rate_limit(stdout: &str) -> Option<QuotaInfo> {
    let mut found: Option<QuotaInfo> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(rl) = val.get("rate_limits").or_else(|| val.get("quota"))
            && let Some(q) = extract_quota_from_value(rl, "codex json")
        {
            found = Some(q);
        }
    }
    found
}

pub fn extract_quota_from_value(val: &Value, source: &str) -> Option<QuotaInfo> {
    let unwrapped = val
        .get("command")
        .and_then(|c| c.get("data"))
        .unwrap_or(val);

    // Real `agy 1.6.1 usage --output-format json` shape:
    // { "command": { "data": { "groups": [{ "name": "Gemini Models", "buckets": [{ "window": "weekly", "remaining_fraction": 0.72, ... }] }] } } }
    if let Some(groups) = unwrapped.get("groups").and_then(Value::as_array) {
        let mut buckets = Vec::new();
        for g in groups {
            let group_name = g
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Account")
                .to_string();
            let Some(raw_buckets) = g.get("buckets").and_then(Value::as_array) else {
                continue;
            };
            for b in raw_buckets {
                let rem_pct = read_f64(b, &["remaining_fraction", "remainingFraction"])
                    .map(|f| (f * 100.0).clamp(0.0, 100.0))
                    .or_else(|| {
                        read_f64(
                            b,
                            &["remaining_percent", "remainingPercent", "percent_remaining"],
                        )
                        .map(|p| p.clamp(0.0, 100.0))
                    })
                    .or_else(|| {
                        read_f64(b, &["used_percent", "usedPercent"])
                            .map(|u| (100.0 - u).clamp(0.0, 100.0))
                    });
                let Some(remaining_percent) = rem_pct else {
                    continue;
                };
                let window = read_str(b, &["window", "id"]).unwrap_or_else(|| "window".to_string());
                let name = read_str(b, &["name"]).unwrap_or_else(|| window.clone());
                let reset_at = read_str(
                    b,
                    &[
                        "reset_time",
                        "reset_at",
                        "resets_at",
                        "resetAt",
                        "window_reset",
                    ],
                );
                let refresh_note = b
                    .get("description")
                    .and_then(Value::as_str)
                    .and_then(extract_refresh_phrase);
                buckets.push(QuotaBucket {
                    group: group_name.clone(),
                    window,
                    name,
                    remaining_percent,
                    reset_at,
                    refresh_note,
                });
            }
        }
        if !buckets.is_empty() {
            // Pick the strictest (lowest remaining %) bucket from Gemini group (or first group).
            let primary_group = buckets
                .iter()
                .find(|b| b.group.to_ascii_lowercase().contains("gemini"))
                .map(|b| b.group.as_str())
                .unwrap_or(buckets[0].group.as_str());
            let strictest = buckets
                .iter()
                .filter(|b| b.group == primary_group)
                .min_by(|a, b| {
                    a.remaining_percent
                        .partial_cmp(&b.remaining_percent)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .unwrap_or(&buckets[0]);
            let rem = strictest.remaining_percent.clamp(0.0, 100.0);
            let used = (100.0 - rem).clamp(0.0, 100.0);
            let reset = strictest
                .refresh_note
                .clone()
                .or_else(|| strictest.reset_at.clone());
            return Some(QuotaInfo {
                source: source.to_string(),
                label: Some(format!("{} · {}", strictest.group, strictest.window)),
                used_percent: Some(used),
                remaining_percent: Some(rem),
                used: None,
                limit: None,
                reset_at: reset,
                note: None,
                buckets,
            });
        }
    }

    let target = unwrapped
        .get("primary")
        .or_else(|| unwrapped.get("quota"))
        .or_else(|| unwrapped.get("usage"))
        .or_else(|| {
            unwrapped
                .get("buckets")
                .and_then(|b| b.as_array())
                .and_then(|a| a.first())
        })
        .or_else(|| {
            unwrapped
                .get("models")
                .and_then(|b| b.as_array())
                .and_then(|a| a.first())
        })
        .or_else(|| unwrapped.as_array().and_then(|a| a.first()))
        .unwrap_or(unwrapped);

    let used_percent = read_f64(
        target,
        &["used_percent", "usedPercent", "utilization_percent"],
    )
    .or_else(|| read_f64(target, &["percent"]));
    let remaining_percent = read_f64(
        target,
        &["remaining_percent", "remainingPercent", "percent_remaining"],
    )
    .or_else(|| {
        read_f64(target, &["remaining_fraction", "remainingFraction"])
            .map(|f| (f * 100.0).clamp(0.0, 100.0))
    });
    let used = read_u64(target, &["used", "requests_used", "consumed"]);
    let limit = read_u64(target, &["limit", "quota_limit", "max", "requests_limit"]);
    let reset_at = read_str(
        target,
        &[
            "reset_at",
            "resets_at",
            "resetAt",
            "reset_time",
            "window_reset",
        ],
    );
    let label = read_str(target, &["label", "name", "model", "window", "plan"]);

    if used_percent.is_some() || remaining_percent.is_some() || (used.is_some() && limit.is_some())
    {
        return Some(QuotaInfo {
            source: source.to_string(),
            label,
            used_percent,
            remaining_percent,
            used,
            limit,
            reset_at,
            note: None,
            buckets: Vec::new(),
        });
    }
    None
}

fn extract_refresh_phrase(desc: &str) -> Option<String> {
    let lower = desc.to_ascii_lowercase();
    for needle in ["refresh in ", "resets in ", "reset in "] {
        if let Some(pos) = lower.find(needle) {
            let start = pos + needle.len();
            let rest = desc[start..].trim().trim_end_matches('.');
            if !rest.is_empty() {
                return Some(format!("in {}", sanitize_and_truncate(rest, 36)));
            }
        }
    }
    None
}

fn read_f64(val: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(n) = val.get(*k).and_then(Value::as_f64) {
            return Some(n);
        }
    }
    None
}

fn read_u64(val: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = val.get(*k).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

fn read_str(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(sanitize_and_truncate(s.trim(), 48));
        }
    }
    None
}

/// Probes `agy models` once with a short bounded timeout (read-only metadata, zero inference).
/// Returns deduplicated model IDs in order; gracefully returns an empty list on error.
pub fn fetch_agy_models(agy_bin: &str, cwd: &Path, timeout: Duration) -> Vec<String> {
    let args = vec!["models".to_string()];
    let Ok(out) = run_command_bounded(agy_bin, &args, cwd, None, timeout) else {
        return Vec::new();
    };
    if out.exit_code != Some(0) {
        return Vec::new();
    }
    parse_agy_models_output(&out.stdout)
}

pub fn parse_agy_models_output(stdout: &str) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return models;
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        collect_model_ids_from_json(&val, &mut models);
        if !models.is_empty() {
            return models;
        }
    }

    for line in trimmed.lines() {
        let clean = strip_ansi_simple(line);
        let t = clean
            .trim()
            .trim_start_matches(['-', '*', '•', '●', '○', '▸'])
            .trim();
        if t.is_empty()
            || t.starts_with("===")
            || t.starts_with("---")
            || t.starts_with("Model")
            || t.starts_with("MODEL")
            || t.starts_with("Available")
            || t.starts_with("Use ")
            || t.starts_with("Within ")
        {
            continue;
        }
        let Some(token) = t.split_whitespace().next() else {
            continue;
        };
        let token = token.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '"' | '\''));
        if is_plausible_model_id(token) && !models.iter().any(|m| m == token) {
            models.push(token.to_string());
            if models.len() >= 30 {
                break;
            }
        }
    }
    models
}

fn collect_model_ids_from_json(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if is_plausible_model_id(s) && !out.iter().any(|m| m == s) {
                        out.push(s.to_string());
                    }
                } else if let Some(obj) = item.as_object() {
                    for key in ["id", "name", "model"] {
                        if let Some(s) = obj.get(key).and_then(Value::as_str)
                            && is_plausible_model_id(s)
                            && !out.iter().any(|m| m == s)
                        {
                            out.push(s.to_string());
                            break;
                        }
                    }
                }
                if out.len() >= 30 {
                    return;
                }
            }
        }
        Value::Object(map) => {
            for key in ["models", "data", "items"] {
                if let Some(sub) = map.get(key) {
                    collect_model_ids_from_json(sub, out);
                }
            }
        }
        _ => {}
    }
}

fn is_plausible_model_id(tok: &str) -> bool {
    if tok.len() < 3 || tok.len() > 80 {
        return false;
    }
    let first = tok.chars().next().unwrap_or(' ');
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    if !tok
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        return false;
    }
    tok.contains('-') || tok.contains('.') || tok.chars().any(|c| c.is_ascii_digit())
}

fn strip_ansi_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_models_text_and_json() {
        let text = "Available models:\n  - gemini-helium  (default)\n  - gemini-neon\n  - claude-sonnet-4\n  - gemini-helium\n";
        let got = parse_agy_models_output(text);
        assert_eq!(got, vec!["gemini-helium", "gemini-neon", "claude-sonnet-4"]);

        let json = r#"{"models":[{"id":"gemini-carbon"},{"id":"gemini-hydrogen"}]}"#;
        assert_eq!(
            parse_agy_models_output(json),
            vec!["gemini-carbon", "gemini-hydrogen"]
        );
    }

    #[test]
    fn parses_agy_usage_with_used_percent_and_reset() {
        let raw = r#"{"used_percent":42.5,"remaining_percent":57.5,"reset_at":"2026-12-19T18:00Z","label":"Gemini Helium"}"#;
        let q = parse_agy_usage_json(raw);
        assert_eq!(q.effective_used_percent(), Some(42.5));
        assert_eq!(q.remaining_percent, Some(57.5));
        assert_eq!(q.reset_at.as_deref(), Some("2026-12-19T18:00Z"));
        assert_eq!(q.label.as_deref(), Some("Gemini Helium"));
    }

    #[test]
    fn parses_codex_jsonl_rate_limits() {
        let jsonl = r#"{"type":"turn.started"}
{"type":"turn.completed","rate_limits":{"primary":{"used_percent":68.0,"resets_at":"in 2h","window":"5h"}}}"#;
        let q = extract_codex_rate_limit(jsonl).expect("expected rate limit");
        assert_eq!(q.effective_used_percent(), Some(68.0));
        assert_eq!(q.reset_at.as_deref(), Some("in 2h"));
    }

    #[test]
    fn handles_unrecognized_agy_usage_gracefully() {
        let q = parse_agy_usage_json("Quota: ok (plain text)");
        assert_eq!(q.effective_used_percent(), None);
        assert!(q.note.as_deref().unwrap_or("").contains("Quota: ok"));
    }

    #[test]
    fn parses_real_agy_161_usage_groups_and_remaining_fraction() {
        let raw = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","description":"You have used some of your weekly limit, it will fully refresh in 6 days, 7 hours.","window":"weekly","remaining_fraction":0.721,"reset_time":"2026-12-26T11:59:03Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","description":"You have used some of your five hour limit, it will fully refresh in 4 hours, 38 minutes.","window":"5h","remaining_fraction":0.863,"reset_time":"2026-12-20T09:08:02Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1.0},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1.0}]}]}}}"#;
        let q = parse_agy_usage_json(raw);
        assert_eq!(q.buckets.len(), 4);
        assert!((q.effective_remaining_percent().unwrap() - 72.1).abs() < 0.05);
        assert!((q.effective_used_percent().unwrap() - 27.9).abs() < 0.05);
        assert_eq!(q.reset_at.as_deref(), Some("in 6 days, 7 hours"));
        assert!(q.is_below_min_remaining(75.0));
        assert!(!q.is_below_min_remaining(50.0));
    }
}
