//! Optional reusable specialist agent profiles from `.qtr/agents.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::sanitize::sanitize_and_truncate;

pub const AGENTS_FILE_REL: &str = ".qtr/agents.toml";
const MAX_AGENT_PROFILES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentProfile {
    pub name: String,
    pub role: String,
    pub instructions: String,
    #[serde(default)]
    pub skill: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentsManifest {
    #[serde(default)]
    agents: Vec<AgentProfile>,
}

pub fn agents_file_path(worktree: &Path) -> PathBuf {
    worktree.join(AGENTS_FILE_REL)
}

/// Loads optional `.qtr/agents.toml`. Missing file returns `(empty, None)`.
pub fn load_agent_profiles(worktree: &Path) -> (Vec<AgentProfile>, Option<String>) {
    let path = agents_file_path(worktree);
    if !path.is_file() {
        return (Vec::new(), None);
    }
    let raw = match fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) => {
            return (
                Vec::new(),
                Some(format!("failed to read {AGENTS_FILE_REL}: {e}")),
            );
        }
    };
    let manifest: AgentsManifest = match toml::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            return (Vec::new(), Some(format!("invalid {AGENTS_FILE_REL}: {e}")));
        }
    };
    let valid: Vec<AgentProfile> = manifest
        .agents
        .into_iter()
        .filter(|a| !a.name.trim().is_empty() && !a.role.trim().is_empty())
        .take(MAX_AGENT_PROFILES)
        .collect();
    (valid, None)
}

/// Renders a compact section for the Lead prompt when repo-custom agents exist.
pub fn format_agent_profiles_for_lead(profiles: &[AgentProfile]) -> String {
    if profiles.is_empty() {
        return String::new();
    }
    let mut out = format!("\nCustom Repo Agent Profiles ({AGENTS_FILE_REL}):\n");
    for p in profiles {
        let skill = p
            .skill
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!(" [skill={}]", s.trim()))
            .unwrap_or_default();
        out.push_str(&format!(
            "- `{}` ({}){skill}: {}\n",
            sanitize_and_truncate(p.name.trim(), 48),
            sanitize_and_truncate(p.role.trim(), 80),
            sanitize_and_truncate(p.instructions.trim(), 240),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_valid_agents_toml_and_formats_for_lead() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-agents-test-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        let qtr_dir = dir.join(".qtr");
        fs::create_dir_all(&qtr_dir).unwrap();
        let (empty, warn) = load_agent_profiles(&dir);
        assert!(empty.is_empty());
        assert!(warn.is_none());

        fs::write(
            qtr_dir.join("agents.toml"),
            r#"
[[agents]]
name = "db-rls-auditor"
role = "Postgres RLS Auditor"
instructions = "Verify ENABLE/FORCE RLS and tenant scoping on all queries."
skill = "security-audit"
"#,
        )
        .unwrap();

        let (profiles, warn) = load_agent_profiles(&dir);
        assert!(warn.is_none());
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "db-rls-auditor");

        let rendered = format_agent_profiles_for_lead(&profiles);
        assert!(rendered.contains("db-rls-auditor"));
        assert!(rendered.contains("skill=security-audit"));
        assert!(rendered.contains("Postgres RLS Auditor"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_agents_toml_gracefully() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-agents-bad-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        let qtr_dir = dir.join(".qtr");
        fs::create_dir_all(&qtr_dir).unwrap();
        fs::write(qtr_dir.join("agents.toml"), "not valid = = toml").unwrap();
        let (profiles, warn) = load_agent_profiles(&dir);
        assert!(profiles.is_empty());
        assert!(warn.is_some());
        let _ = fs::remove_dir_all(&dir);
    }
}
