use std::path::Path;

use crate::config::{AgyConfig, AgyLeadConfig, CodexConfig, EngineMode, EnginePreferences};
use crate::prompt::HintContext;
use crate::skills::discover_skills;

pub(super) fn parse_lead_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

pub(super) fn parse_dev_effort(raw: &str) -> Option<&'static str> {
    parse_lead_effort(raw)
}

pub(super) fn push_unique(list: &mut Vec<String>, item: &str) {
    let trimmed = item.trim();
    if !trimmed.is_empty() && !list.iter().any(|x| x == trimmed) {
        list.push(trimmed.to_string());
    }
}

pub(super) fn lead_model_choices(
    engine_mode: EngineMode,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    discovered_agy: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    match engine_mode {
        EngineMode::AgySolo => {
            push_unique(&mut out, &agy_lead_cfg.model);
            for m in discovered_agy {
                push_unique(&mut out, m);
            }
            for m in [
                "gemini-helium",
                "gemini-neon",
                "gemini-carbon",
                "gemini-hydrogen",
            ] {
                push_unique(&mut out, m);
            }
        }
        _ => {
            if !codex_cfg.model.to_ascii_lowercase().starts_with("gemini-") {
                push_unique(&mut out, &codex_cfg.model);
            }
            for m in [
                "gpt-6.1-terra",
                "gpt-6.2-sol",
                "gpt-5.4",
                "gpt-5.3-codex",
                "gpt-5.2-codex",
                "gpt-5.1-codex",
                "gpt-5-codex",
                "gpt-5",
                "o3",
                "o4-mini",
            ] {
                push_unique(&mut out, m);
            }
        }
    }
    out
}

pub(super) fn dev_model_choices(agy_cfg: &AgyConfig, discovered_agy: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    push_unique(&mut out, &agy_cfg.model);
    for m in discovered_agy {
        push_unique(&mut out, m);
    }
    for m in [
        "gemini-helium",
        "gemini-neon",
        "gemini-carbon",
        "gemini-hydrogen",
    ] {
        push_unique(&mut out, m);
    }
    out
}

pub(super) fn build_hint_context(
    worktree: &Path,
    engine_mode: EngineMode,
    codex_cfg: &CodexConfig,
    agy_lead_cfg: &AgyLeadConfig,
    agy_cfg: &AgyConfig,
    discovered_agy: &[String],
) -> HintContext {
    let (skills, _) = discover_skills(worktree);
    HintContext {
        skill_ids: skills.into_iter().map(|s| s.id).collect(),
        lead_models: lead_model_choices(engine_mode, codex_cfg, agy_lead_cfg, discovered_agy),
        dev_models: dev_model_choices(agy_cfg, discovered_agy),
    }
}

/// Pref key for the Lead model slot of an engine mode (`agy` for AGY-Solo, otherwise `codex`).
pub(super) fn lead_pref_key(engine_mode: EngineMode) -> &'static str {
    match engine_mode {
        EngineMode::AgySolo => "agy",
        _ => "codex",
    }
}

/// Resolves the saved Lead model for the active engine: the per-provider entry first, then the
/// legacy shared `lead_model` only if its family matches the active provider.
pub(super) fn saved_lead_model_for(
    prefs: &EnginePreferences,
    engine_mode: EngineMode,
) -> Option<String> {
    let key = lead_pref_key(engine_mode);
    prefs.lead_models.get(key).cloned().or_else(|| {
        prefs
            .lead_model
            .clone()
            .filter(|m| is_openai_model_id(m) == (key == "codex"))
    })
}

/// True for OpenAI / ChatGPT model ids (`gpt-*`, `o3`, `o4-*`, `codex-*`) that only Codex can run.
pub(super) fn is_openai_model_id(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("gpt-")
        || m.starts_with("codex-")
        || m == "o3"
        || m.starts_with("o3-")
        || m.starts_with("o4-")
        || m == "o1"
}

pub(super) fn apply_lead_model(
    engine_mode: EngineMode,
    codex_cfg: &mut CodexConfig,
    agy_lead_cfg: &mut AgyLeadConfig,
    prefs: &mut EnginePreferences,
    state_dir: &Path,
    model: &str,
    effort: Option<&str>,
) {
    match engine_mode {
        EngineMode::AgySolo => {
            agy_lead_cfg.model = model.to_string();
            if let Some(e) = effort.and_then(parse_lead_effort) {
                agy_lead_cfg.effort = e.to_string();
                prefs.lead_effort = Some(e.to_string());
            }
        }
        _ => {
            codex_cfg.model = model.to_string();
            if let Some(e) = effort.and_then(parse_lead_effort) {
                codex_cfg.reasoning_effort = e.to_string();
                prefs.lead_effort = Some(e.to_string());
            }
        }
    }
    prefs.lead_model = Some(model.to_string());
    prefs
        .lead_models
        .insert(lead_pref_key(engine_mode).to_string(), model.to_string());
    let _ = prefs.save(state_dir);
}

pub(super) fn apply_dev_model(
    agy_cfg: &mut AgyConfig,
    prefs: &mut EnginePreferences,
    state_dir: &Path,
    model: &str,
    effort: Option<&str>,
) {
    agy_cfg.model = model.to_string();
    prefs.dev_model = Some(model.to_string());
    if let Some(e) = effort.and_then(parse_dev_effort) {
        agy_cfg.effort = e.to_string();
        prefs.dev_effort = Some(e.to_string());
    }
    let _ = prefs.save(state_dir);
}

#[cfg(test)]
mod pref_tests {
    use super::*;

    #[test]
    fn lead_model_prefs_never_leak_between_providers() {
        assert!(is_openai_model_id("gpt-5.4"));
        assert!(is_openai_model_id("o4-mini"));
        assert!(!is_openai_model_id("gemini-helium"));

        // Legacy shared slot holding a Gemini model must not reach Codex...
        let legacy = EnginePreferences {
            lead_model: Some("gemini-helium".to_string()),
            ..EnginePreferences::default()
        };
        assert_eq!(saved_lead_model_for(&legacy, EngineMode::Dual), None);
        // ...but is still valid for AGY-Solo.
        assert_eq!(
            saved_lead_model_for(&legacy, EngineMode::AgySolo).as_deref(),
            Some("gemini-helium")
        );

        // Per-provider entries win and stay independent.
        let mut both = EnginePreferences::default();
        both.lead_models
            .insert("codex".to_string(), "gpt-5.4".to_string());
        both.lead_models
            .insert("agy".to_string(), "gemini-neon".to_string());
        assert_eq!(
            saved_lead_model_for(&both, EngineMode::Dual).as_deref(),
            Some("gpt-5.4")
        );
        assert_eq!(
            saved_lead_model_for(&both, EngineMode::AgySolo).as_deref(),
            Some("gemini-neon")
        );
    }

    #[test]
    fn preferences_with_per_provider_models_round_trip_through_toml() {
        let dir = std::env::temp_dir().join(format!("qtr-prefs-rt-{}", std::process::id()));
        let mut prefs = EnginePreferences {
            lead_model: Some("gpt-5.4".to_string()),
            ..EnginePreferences::default()
        };
        prefs
            .lead_models
            .insert("codex".to_string(), "gpt-5.4".to_string());
        prefs.save(&dir).unwrap();
        let loaded = EnginePreferences::load(&dir).expect("prefs reload");
        assert_eq!(
            loaded.lead_models.get("codex").map(String::as_str),
            Some("gpt-5.4")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
