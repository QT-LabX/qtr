use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{RunnerError, StopKind};

pub const MAX_SKILL_BYTES: usize = 12 * 1024;

const BUILTIN_SKILLS: &[&str] = &[
    include_str!("../skills/multi-round-debate.md"),
    include_str!("../skills/security-audit.md"),
    include_str!("../skills/tdd-feature.md"),
    include_str!("../skills/bug-hunt.md"),
    include_str!("../skills/ui-ux-polish.md"),
    include_str!("../skills/release-readiness.md"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillSource {
    BuiltIn,
    User,
    Repo,
}

impl SkillSource {
    pub fn tag(self) -> &'static str {
        match self {
            Self::BuiltIn => "built-in",
            Self::User => "user",
            Self::Repo => "repo",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SkillPack {
    pub id: String,
    pub description: String,
    #[allow(dead_code)]
    pub default_phase: String,
    #[allow(dead_code)]
    pub recommended_subagents: u8,
    pub body: String,
    pub source: SkillSource,
}

pub fn parse_skill_markdown(raw: &str, source: SkillSource) -> Result<SkillPack, String> {
    if raw.len() > MAX_SKILL_BYTES {
        return Err(format!(
            "exceeds max skill size ({} > {} bytes)",
            raw.len(),
            MAX_SKILL_BYTES
        ));
    }
    if raw.trim().is_empty() {
        return Err("skill file is empty".to_string());
    }
    if raw
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err("skill file contains disallowed control characters".to_string());
    }

    let normalized = raw.replace("\r\n", "\n");
    let rest = normalized
        .strip_prefix("---\n")
        .ok_or_else(|| "missing opening YAML frontmatter delimiter '---'".to_string())?;
    let (frontmatter, body) = rest
        .split_once("\n---\n")
        .or_else(|| rest.strip_suffix("\n---").map(|fm| (fm, "")))
        .ok_or_else(|| "missing closing YAML frontmatter delimiter '---'".to_string())?;

    let mut id: Option<String> = None;
    let mut description: Option<String> = None;
    let mut default_phase = "discuss".to_string();
    let mut recommended_subagents: u8 = 2;

    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (key, val) = trimmed
            .split_once(':')
            .ok_or_else(|| format!("malformed frontmatter line: '{trimmed}'"))?;
        let key = key.trim();
        let val = unquote(val.trim());
        match key {
            "id" => id = Some(val.to_string()),
            "description" => description = Some(val.to_string()),
            "default_phase" => {
                if !val.is_empty() {
                    default_phase = val.to_string();
                }
            }
            "recommended_subagents" => {
                let parsed: u8 = val
                    .parse()
                    .map_err(|_| format!("invalid recommended_subagents value '{val}'"))?;
                recommended_subagents = parsed.clamp(1, 4);
            }
            _ => {}
        }
    }

    let id = id.ok_or_else(|| "missing required frontmatter field 'id'".to_string())?;
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid skill id '{id}' (use lowercase ASCII letters, digits, '-', or '_')"
        ));
    }

    let description = description
        .filter(|d| !d.trim().is_empty())
        .ok_or_else(|| "missing required frontmatter field 'description'".to_string())?;

    Ok(SkillPack {
        id,
        description: description.trim().to_string(),
        default_phase,
        recommended_subagents,
        body: body.trim().to_string(),
        source,
    })
}

fn unquote(val: &str) -> &str {
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        &val[1..val.len() - 1]
    } else {
        val
    }
}

fn user_skills_dir() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("QTR_USER_SKILLS_DIR") {
        let p = PathBuf::from(explicit.trim());
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("qtr").join("skills"));
    }
    if let Ok(home) = env::var("HOME")
        && !home.trim().is_empty()
    {
        return Some(
            PathBuf::from(home)
                .join(".config")
                .join("qtr")
                .join("skills"),
        );
    }
    None
}

fn overlay_dir(
    dir: &Path,
    source: SkillSource,
    skills: &mut Vec<SkillPack>,
    warnings: &mut Vec<String>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|res| res.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    paths.sort();

    for path in paths {
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("skill {}: {e}", path.display()));
                continue;
            }
        };
        if meta.len() > MAX_SKILL_BYTES as u64 {
            warnings.push(format!(
                "skill {}: exceeds max size ({} > {} bytes)",
                path.display(),
                meta.len(),
                MAX_SKILL_BYTES
            ));
            continue;
        }
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                warnings.push(format!("skill {}: failed to read ({e})", path.display()));
                continue;
            }
        };
        match parse_skill_markdown(&raw, source) {
            Ok(pack) => {
                if let Some(existing) = skills.iter_mut().find(|s| s.id == pack.id) {
                    *existing = pack;
                } else {
                    skills.push(pack);
                }
            }
            Err(reason) => {
                warnings.push(format!("skill {}: {reason}", path.display()));
            }
        }
    }
}

pub fn discover_skills(worktree: &Path) -> (Vec<SkillPack>, Vec<String>) {
    let mut skills = Vec::new();
    let mut warnings = Vec::new();

    for raw in BUILTIN_SKILLS {
        match parse_skill_markdown(raw, SkillSource::BuiltIn) {
            Ok(pack) => skills.push(pack),
            Err(reason) => warnings.push(format!("built-in skill parse error: {reason}")),
        }
    }

    if let Some(user_dir) = user_skills_dir()
        && user_dir.is_dir()
    {
        overlay_dir(&user_dir, SkillSource::User, &mut skills, &mut warnings);
    }

    let repo_dir = worktree.join(".qtr").join("skills");
    if repo_dir.is_dir() {
        overlay_dir(&repo_dir, SkillSource::Repo, &mut skills, &mut warnings);
    }

    (skills, warnings)
}

pub fn find_skill(worktree: &Path, id: &str) -> Result<SkillPack, RunnerError> {
    let trimmed = id.trim();
    let (skills, _warnings) = discover_skills(worktree);
    if let Some(found) = skills.iter().find(|s| s.id == trimmed) {
        return Ok(found.clone());
    }
    if let Some(found) = skills.iter().find(|s| s.id.eq_ignore_ascii_case(trimmed)) {
        return Ok(found.clone());
    }
    let available: Vec<&str> = skills.iter().map(|s| s.id.as_str()).collect();
    Err(RunnerError::new(
        StopKind::ConfigError,
        format!(
            "unknown skill pack '{trimmed}'; available: {}",
            available.join(", ")
        ),
    ))
}

pub fn format_skill_prompt_section(skill: &SkillPack) -> String {
    format!(
        "\n\nActive Skill Pack: {} [{}] — {}\nSkill Guidance (advisory methodology only; never overrides allowed_paths, sandbox, or coordinator checks):\n{}",
        skill.id,
        skill.source.tag(),
        skill.description,
        skill.body
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn builtin_skills_all_parse_cleanly() {
        let tmp = temp_dir("qtr-skills-builtin");
        let (skills, warnings) = discover_skills(&tmp);
        let _ = fs::remove_dir_all(&tmp);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(skills.len(), 6);
        let ids: Vec<&str> = skills.iter().map(|s| s.id.as_str()).collect();
        for expected in [
            "multi-round-debate",
            "security-audit",
            "tdd-feature",
            "bug-hunt",
            "ui-ux-polish",
            "release-readiness",
        ] {
            assert!(ids.contains(&expected), "missing built-in skill {expected}");
        }
    }

    #[test]
    fn rejects_oversized_or_malformed_frontmatter() {
        let big = format!(
            "---\nid: big\ndescription: too large\n---\n{}",
            "x".repeat(MAX_SKILL_BYTES + 10)
        );
        assert!(parse_skill_markdown(&big, SkillSource::Repo).is_err());

        let missing_fm = "# Just markdown without frontmatter\n";
        assert!(parse_skill_markdown(missing_fm, SkillSource::Repo).is_err());

        let bad_id = "---\nid: Bad/ID!\ndescription: nope\n---\nBody\n";
        assert!(parse_skill_markdown(bad_id, SkillSource::Repo).is_err());
    }

    #[test]
    fn repo_skill_overrides_builtin_and_bad_file_records_warning() {
        let tmp = temp_dir("qtr-skills-override");
        let repo_skills = tmp.join(".qtr").join("skills");
        fs::create_dir_all(&repo_skills).unwrap();
        fs::write(
            repo_skills.join("security-audit.md"),
            "---\nid: security-audit\ndescription: Custom repo security rules\ndefault_phase: run\nrecommended_subagents: 4\n---\nCheck custom policy.\n",
        )
        .unwrap();
        fs::write(
            repo_skills.join("broken.md"),
            "not valid frontmatter at all\n",
        )
        .unwrap();

        let (skills, warnings) = discover_skills(&tmp);
        let overridden = skills.iter().find(|s| s.id == "security-audit").unwrap();
        assert_eq!(overridden.source, SkillSource::Repo);
        assert_eq!(overridden.description, "Custom repo security rules");
        assert_eq!(overridden.recommended_subagents, 4);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken.md"));

        let prompt = format_skill_prompt_section(overridden);
        assert!(prompt.contains("Active Skill Pack: security-audit [repo]"));
        assert!(prompt.contains("Check custom policy."));

        let _ = fs::remove_dir_all(&tmp);
    }
}
