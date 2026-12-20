use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::error::{RunnerError, StopKind};
use crate::sanitize::sanitize_and_truncate;

pub const MAX_SKILL_BYTES: usize = 12 * 1024;
const MAX_ONLINE_RESPONSE_BYTES: usize = 128 * 1024;
const SKILLS_SH_SEARCH_URL: &str = "https://skills.sh/api/search";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillRoutingMode {
    /// Lead receives a tiny enabled-only catalog (`id: description`) and routes 0–1 skill per sub-agent.
    #[default]
    Auto,
    /// Only the owner-pinned `/skill <name>` skill is used (Lead does not auto-pick other skills).
    Manual,
}

impl SkillRoutingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }

    pub fn parse_opt(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("manual") | Some("pinned") | Some("strict") => Self::Manual,
            _ => Self::Auto,
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "smart" | "lead" => Ok(Self::Auto),
            "manual" | "pinned" | "strict" => Ok(Self::Manual),
            other => Err(RunnerError::new(
                StopKind::ConfigError,
                format!("unknown skill mode '{other}' (expected auto or manual)"),
            )),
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
    pub path: Option<PathBuf>,
}

impl SkillPack {
    pub fn approx_tokens(&self) -> usize {
        self.body.len().div_ceil(4)
    }
}

#[derive(Debug, Clone)]
pub struct ExternalSkillCandidate {
    pub id: String,
    pub description: String,
    pub path: PathBuf,
    pub origin: String,
    pub size_bytes: u64,
    pub raw_valid: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LocalSkillSearchHit {
    pub id: String,
    pub description: String,
    pub source_label: String,
    pub installed: bool,
    pub enabled: bool,
    pub valid: bool,
    pub size_bytes: u64,
    pub score: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineSkillHit {
    pub id: String,
    pub source: String,
    pub skill_id: String,
    pub name: String,
    pub installs: Option<u64>,
}

pub fn is_valid_skill_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

pub fn is_skill_enabled(id: &str, disabled: &[String]) -> bool {
    !disabled.iter().any(|d| d.eq_ignore_ascii_case(id))
}

pub fn parse_skill_markdown(raw: &str, source: SkillSource) -> Result<SkillPack, String> {
    parse_skill_markdown_with_path(raw, source, None)
}

pub fn parse_skill_markdown_with_path(
    raw: &str,
    source: SkillSource,
    path: Option<PathBuf>,
) -> Result<SkillPack, String> {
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
    let mut name_fallback: Option<String> = None;
    let mut description: Option<String> = None;
    let mut default_phase = "discuss".to_string();
    let mut recommended_subagents: u8 = 2;

    let fm_lines: Vec<&str> = frontmatter.lines().collect();
    let mut i = 0;
    while i < fm_lines.len() {
        let trimmed = fm_lines[i].trim();
        i += 1;
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Skip nested YAML list items / block lines beneath keys we don't interpret.
        if fm_lines[i - 1].starts_with(' ') || fm_lines[i - 1].starts_with('\t') {
            continue;
        }
        let Some((key, raw_val)) = trimmed.split_once(':') else {
            return Err(format!("malformed frontmatter line: '{trimmed}'"));
        };
        let key = key.trim();
        let val = unquote(raw_val.trim());

        // Support YAML folded/literal scalar descriptions (`description: >` or `|`).
        let resolved_val = if matches!(val, ">" | "|" | ">-" | "|-") {
            let mut folded = Vec::new();
            while i < fm_lines.len() {
                let next = fm_lines[i];
                if next.starts_with(' ') || next.starts_with('\t') {
                    folded.push(next.trim());
                    i += 1;
                } else if next.trim().is_empty() {
                    i += 1;
                } else {
                    break;
                }
            }
            folded.join(" ")
        } else {
            val.to_string()
        };

        match key {
            "id" => id = Some(resolved_val),
            "name" => name_fallback = Some(resolved_val),
            "description" => description = Some(resolved_val),
            "default_phase" => {
                if !resolved_val.is_empty() {
                    default_phase = resolved_val;
                }
            }
            "recommended_subagents" => {
                let parsed: u8 = resolved_val
                    .parse()
                    .map_err(|_| format!("invalid recommended_subagents value '{resolved_val}'"))?;
                recommended_subagents = parsed.clamp(1, 4);
            }
            _ => {}
        }
    }

    let final_id = id.or(name_fallback).ok_or_else(|| {
        "missing required frontmatter field 'id' (or Agent Skills 'name')".to_string()
    })?;
    if !is_valid_skill_id(&final_id) {
        return Err(format!(
            "invalid skill id '{final_id}' (use lowercase ASCII letters, digits, '-', or '_')"
        ));
    }

    let description = description
        .filter(|d| !d.trim().is_empty())
        .ok_or_else(|| "missing required frontmatter field 'description'".to_string())?;

    Ok(SkillPack {
        id: final_id,
        description: description.trim().to_string(),
        default_phase,
        recommended_subagents,
        body: body.trim().to_string(),
        source,
        path,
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

pub fn user_skills_dir() -> Option<PathBuf> {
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

pub fn repo_skills_dir(worktree: &Path) -> PathBuf {
    worktree.join(".qtr").join("skills")
}

/// Returns external local Agent Skills directories (`~/.agents/skills`, `~/.gemini/config/skills`,
/// or `$QTR_EXTERNAL_SKILLS_DIRS` colon-separated override for tests).
pub fn external_skill_roots() -> Vec<(String, PathBuf)> {
    if let Ok(override_raw) = env::var("QTR_EXTERNAL_SKILLS_DIRS") {
        let trimmed = override_raw.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        return trimmed
            .split(':')
            .filter(|s| !s.trim().is_empty())
            .enumerate()
            .map(|(idx, p)| {
                let path = PathBuf::from(p.trim());
                let label = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| format!("ext:{n}"))
                    .unwrap_or_else(|| format!("ext:{idx}"));
                (label, path)
            })
            .collect();
    }

    let mut roots = Vec::new();
    if let Ok(home) = env::var("HOME")
        && !home.trim().is_empty()
    {
        let h = PathBuf::from(home);
        roots.push((
            "~/.agents/skills".to_string(),
            h.join(".agents").join("skills"),
        ));
        roots.push((
            "~/.gemini/config/skills".to_string(),
            h.join(".gemini").join("config").join("skills"),
        ));
    }
    roots
}

/// Scans external local Agent Skills directories (`<dir>/<skill>/SKILL.md` or `<dir>/*.md`)
/// without automatically activating them inside `qtr`.
pub fn discover_external_local_skills() -> Vec<ExternalSkillCandidate> {
    let mut out = Vec::new();
    for (origin, root) in external_skill_roots() {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
        paths.sort();

        for p in paths {
            let skill_md = if p.is_dir() {
                let candidate = p.join("SKILL.md");
                if candidate.is_file() {
                    candidate
                } else {
                    continue;
                }
            } else if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md") {
                p
            } else {
                continue;
            };

            let size_bytes = fs::metadata(&skill_md).map(|m| m.len()).unwrap_or(0);
            let fallback_id = skill_md
                .parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
                .filter(|_| skill_md.file_name().and_then(|n| n.to_str()) == Some("SKILL.md"))
                .or_else(|| skill_md.file_stem().and_then(|n| n.to_str()))
                .unwrap_or("skill")
                .to_ascii_lowercase();

            if size_bytes > MAX_SKILL_BYTES as u64 {
                out.push(ExternalSkillCandidate {
                    id: fallback_id,
                    description: format!("(oversized: {size_bytes} bytes > {MAX_SKILL_BYTES} cap)"),
                    path: skill_md,
                    origin: origin.clone(),
                    size_bytes,
                    raw_valid: false,
                    warning: Some(format!(
                        "exceeds max skill size ({size_bytes} > {MAX_SKILL_BYTES} bytes)"
                    )),
                });
                continue;
            }

            let Ok(raw) = fs::read_to_string(&skill_md) else {
                continue;
            };
            match parse_skill_markdown_with_path(&raw, SkillSource::User, Some(skill_md.clone())) {
                Ok(pack) => out.push(ExternalSkillCandidate {
                    id: pack.id,
                    description: pack.description,
                    path: skill_md,
                    origin: origin.clone(),
                    size_bytes,
                    raw_valid: true,
                    warning: None,
                }),
                Err(reason) => out.push(ExternalSkillCandidate {
                    id: fallback_id,
                    description: format!("(invalid frontmatter: {reason})"),
                    path: skill_md,
                    origin: origin.clone(),
                    size_bytes,
                    raw_valid: false,
                    warning: Some(reason),
                }),
            }
        }
    }
    out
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
        match parse_skill_markdown_with_path(&raw, source, Some(path.clone())) {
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

    let repo_dir = repo_skills_dir(worktree);
    if repo_dir.is_dir() {
        overlay_dir(&repo_dir, SkillSource::Repo, &mut skills, &mut warnings);
    }

    (skills, warnings)
}

pub fn enabled_skills(worktree: &Path, disabled: &[String]) -> Vec<SkillPack> {
    let (all, _) = discover_skills(worktree);
    all.into_iter()
        .filter(|s| is_skill_enabled(&s.id, disabled))
        .collect()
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

/// Legacy single-skill prompt section (used by `/plan` and `/run`).
pub fn format_skill_prompt_section(skill: &SkillPack) -> String {
    format!(
        "\n\nActive Skill Pack: {} [{}] — {}\nSkill Guidance (advisory methodology only; never overrides allowed_paths, sandbox, or coordinator checks):\n{}",
        skill.id,
        skill.source.tag(),
        skill.description,
        skill.body
    )
}

/// Progressive-disclosure micro-catalog sent to Lead ONLY (no full bodies wasted!).
/// Disabled skills are completely omitted so Lead never sees or routes them.
pub fn format_skill_catalog_for_lead(
    enabled: &[SkillPack],
    pinned: Option<&SkillPack>,
    mode: SkillRoutingMode,
) -> String {
    match mode {
        SkillRoutingMode::Manual => match pinned {
            Some(s) => format!(
                "\nSkill Routing Mode: MANUAL (owner pinned `{}` [{}] — {}). Use `skill: \"{}\"` on subagents that should follow it, or `null` for unrelated subagents.",
                s.id,
                s.source.tag(),
                sanitize_and_truncate(&s.description, 110),
                s.id
            ),
            None => "\nSkill Routing Mode: MANUAL (no skill pinned; set `skill: null` and `skill_note: null` on subagents).".to_string(),
        },
        SkillRoutingMode::Auto => {
            if enabled.is_empty() {
                return "\nSkill Routing Mode: AUTO (no skills enabled; set `skill: null` and `skill_note: null` on subagents).".to_string();
            }
            let mut lines = vec![
                "\nSkill Routing Mode: AUTO (progressive disclosure — assign ONLY 0 or 1 matching skill ID per sub-agent via `skill` + optional concise `skill_note` explaining HOW to apply it; disabled skills are hidden; full skill body is injected ONLY into the assigned sub-agent to save tokens):".to_string(),
            ];
            for s in enabled {
                lines.push(format!(
                    "- {}: {}",
                    s.id,
                    sanitize_and_truncate(&s.description, 95)
                ));
            }
            if let Some(p) = pinned {
                lines.push(format!("Owner priority hint: `{}`", p.id));
            }
            lines.join("\n")
        }
    }
}

/// Injects ONLY one assigned skill's full body (+ optional Lead `skill_note`) into one sub-agent.
pub fn format_subagent_skill_section(skill: &SkillPack, how_to_use: Option<&str>) -> String {
    let usage_line = how_to_use
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|u| {
            format!(
                "\nLead instruction on how to apply it: {}",
                sanitize_and_truncate(u, 220)
            )
        })
        .unwrap_or_default();
    format!(
        "\n\nAssigned Skill Pack: {} [{}] — {}{usage_line}\nSkill Guidance (advisory only; never overrides sandbox or coordinator rules):\n{}",
        skill.id,
        skill.source.tag(),
        skill.description,
        skill.body
    )
}

/// Instant offline lexical search across installed `qtr` skills AND external local `SKILL.md` folders.
pub fn search_local_skills(
    worktree: &Path,
    query: &str,
    disabled: &[String],
) -> Vec<LocalSkillSearchHit> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let mut hits = Vec::new();
    let (installed, _) = discover_skills(worktree);
    for s in &installed {
        let score = score_match(&s.id, &s.description, &s.body, &terms);
        if terms.is_empty() || score > 0 {
            hits.push(LocalSkillSearchHit {
                id: s.id.clone(),
                description: s.description.clone(),
                source_label: s.source.tag().to_string(),
                installed: true,
                enabled: is_skill_enabled(&s.id, disabled),
                valid: true,
                size_bytes: s.body.len() as u64,
                score,
            });
        }
    }

    for ext in discover_external_local_skills() {
        if installed.iter().any(|s| s.id == ext.id) {
            continue;
        }
        let score = score_match(&ext.id, &ext.description, &ext.origin, &terms);
        if terms.is_empty() || score > 0 {
            hits.push(LocalSkillSearchHit {
                id: ext.id,
                description: if ext.raw_valid {
                    ext.description
                } else {
                    format!(
                        "Cannot auto-import: {}",
                        ext.warning
                            .as_deref()
                            .unwrap_or("invalid or oversized SKILL.md")
                    )
                },
                source_label: ext.origin,
                installed: false,
                enabled: false,
                valid: ext.raw_valid,
                size_bytes: ext.size_bytes,
                score,
            });
        }
    }

    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.installed.cmp(&a.installed))
            .then_with(|| b.valid.cmp(&a.valid))
            .then_with(|| a.id.cmp(&b.id))
    });
    hits
}

fn score_match(id: &str, desc: &str, extra: &str, terms: &[String]) -> usize {
    if terms.is_empty() {
        return 1;
    }
    let id_l = id.to_ascii_lowercase();
    let desc_l = desc.to_ascii_lowercase();
    let extra_l = extra.to_ascii_lowercase();
    let mut score = 0usize;
    for t in terms {
        if id_l == *t {
            score += 10;
        } else if id_l.contains(t) {
            score += 6;
        }
        if desc_l.contains(t) {
            score += 3;
        }
        if extra_l.contains(t) {
            score += 1;
        }
    }
    score
}

/// Percent-encodes a query component safely for HTTPS query strings.
pub fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Explicit read-only online search against the public `skills.sh` search API (via `curl` argv array).
pub fn search_online_skills(query: &str, limit: usize) -> Result<Vec<OnlineSkillHit>, RunnerError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            "search query must not be empty",
        ));
    }
    let capped = limit.clamp(1, 15);
    let url = format!(
        "{SKILLS_SH_SEARCH_URL}?q={}&limit={capped}",
        percent_encode_query(trimmed)
    );
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "10", "--proto", "=https", &url])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("failed to run curl for online skill search: {e}"),
            )
        })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(RunnerError::new(
            StopKind::IoError,
            format!(
                "online skill search failed: {}",
                sanitize_and_truncate(err.trim(), 180)
            ),
        ));
    }
    if out.stdout.len() > MAX_ONLINE_RESPONSE_BYTES {
        return Err(RunnerError::new(
            StopKind::IoError,
            "online skill search response exceeded size cap",
        ));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    parse_online_skills_json(&body)
}

pub fn parse_online_skills_json(raw: &str) -> Result<Vec<OnlineSkillHit>, RunnerError> {
    let val: Value = serde_json::from_str(raw).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("invalid skills.sh JSON response: {e}"),
        )
    })?;
    let arr = val
        .get("skills")
        .or_else(|| val.get("data"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            RunnerError::new(
                StopKind::InvalidModelOutput,
                "skills.sh response missing `skills` array",
            )
        })?;

    let mut hits = Vec::new();
    for item in arr {
        let Some(source) = item.get("source").and_then(Value::as_str) else {
            continue;
        };
        let skill_id = item
            .get("skillId")
            .or_else(|| item.get("slug"))
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("skill");
        let name = item.get("name").and_then(Value::as_str).unwrap_or(skill_id);
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{source}/{skill_id}"));
        let installs = item.get("installs").and_then(Value::as_u64);
        hits.push(OnlineSkillHit {
            id,
            source: source.to_string(),
            skill_id: skill_id.to_string(),
            name: name.to_string(),
            installs,
        });
    }
    Ok(hits)
}

/// Generates safe candidate `raw.githubusercontent.com` URLs for a `skills.sh` `owner/repo/skill` entry.
pub fn resolve_github_skill_raw_urls(source: &str, skill_id: &str) -> Vec<String> {
    let parts: Vec<&str> = source.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
        || skill_id.is_empty()
        || !skill_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Vec::new();
    }
    let repo = format!("{}/{}", parts[0], parts[1]);
    vec![
        format!("https://raw.githubusercontent.com/{repo}/main/skills/{skill_id}/SKILL.md"),
        format!("https://raw.githubusercontent.com/{repo}/main/{skill_id}/SKILL.md"),
        format!("https://raw.githubusercontent.com/{repo}/main/SKILL.md"),
        format!("https://raw.githubusercontent.com/{repo}/master/skills/{skill_id}/SKILL.md"),
        format!("https://raw.githubusercontent.com/{repo}/master/{skill_id}/SKILL.md"),
        format!("https://raw.githubusercontent.com/{repo}/master/SKILL.md"),
    ]
}

/// Fetches a single Markdown skill strictly over HTTPS with strict size & timeout bounds.
pub fn fetch_https_markdown(url: &str) -> Result<String, RunnerError> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            "only https:// URLs are allowed for skill installation",
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("://localhost") || lower.contains("://127.") || lower.contains("://[::1]") {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            "refusing loopback URL for remote skill fetch",
        ));
    }
    let max_bytes = MAX_SKILL_BYTES.to_string();
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "12",
            "--proto",
            "=https",
            "--max-filesize",
            &max_bytes,
            trimmed,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("curl failed: {e}")))?;
    if !out.status.success() {
        return Err(RunnerError::new(
            StopKind::IoError,
            format!("failed to download skill from {trimmed}"),
        ));
    }
    if out.stdout.len() > MAX_SKILL_BYTES {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "downloaded skill exceeds max size ({} > {MAX_SKILL_BYTES} bytes)",
                out.stdout.len()
            ),
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| {
        RunnerError::new(
            StopKind::ConfigError,
            "downloaded skill is not valid UTF-8 text",
        )
    })
}

/// Validates and writes pure Markdown skill text into `target_dir/<id>.md`.
/// Never copies scripts, binaries, or sibling directories.
pub fn install_skill_markdown(
    target_dir: &Path,
    source: SkillSource,
    raw_md: &str,
) -> Result<(SkillPack, PathBuf), RunnerError> {
    let pack = parse_skill_markdown(raw_md, source)
        .map_err(|e| RunnerError::new(StopKind::ConfigError, format!("invalid skill: {e}")))?;
    fs::create_dir_all(target_dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("create skills dir {}: {e}", target_dir.display()),
        )
    })?;
    let dest = target_dir.join(format!("{}.md", pack.id));
    fs::write(&dest, raw_md.as_bytes()).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("write skill {}: {e}", dest.display()),
        )
    })?;
    let mut installed = pack;
    installed.path = Some(dest.clone());
    Ok((installed, dest))
}

pub fn scaffold_skill_template(
    target_dir: &Path,
    id: &str,
    description: &str,
    source: SkillSource,
) -> Result<PathBuf, RunnerError> {
    if !is_valid_skill_id(id) {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("invalid skill id '{id}' (use lowercase letters, digits, '-', or '_')"),
        ));
    }
    let clean_desc = if description.trim().is_empty() {
        format!("Custom {id} guidance for QTR agents")
    } else {
        description.trim().to_string()
    };
    let template = format!(
        "---\nid: {id}\ndescription: {clean_desc}\ndefault_phase: discuss\nrecommended_subagents: 2\n---\n\n# {id}\n\n## Focus\n- Describe the exact checks, conventions, or steps the assigned agent should follow.\n\n## Rules\n- Separate verified facts from unverified assumptions.\n- Stay concise and scoped strictly to the assigned task.\n"
    );
    let (_, path) = install_skill_markdown(target_dir, source, &template)?;
    Ok(path)
}

pub fn remove_skill_file(skill: &SkillPack) -> Result<PathBuf, RunnerError> {
    if skill.source == SkillSource::BuiltIn {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "built-in skill '{}' cannot be deleted (use `/skill disable {}` instead)",
                skill.id, skill.id
            ),
        ));
    }
    let Some(ref path) = skill.path else {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("skill '{}' has no removable file path", skill.id),
        ));
    };
    fs::remove_file(path).map_err(|e| {
        RunnerError::new(StopKind::IoError, format!("remove {}: {e}", path.display()))
    })?;
    Ok(path.clone())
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
    fn parses_agent_skills_standard_skill_md_with_name_and_folded_desc() {
        let md = "---\nname: rust-perf\ndescription: >\n  Optimize Rust allocations\n  and hot loops safely.\nmetadata:\n  author: qtlabx\n---\n# Rust Perf\nProfile first before optimizing.\n";
        let pack = parse_skill_markdown(md, SkillSource::User).unwrap();
        assert_eq!(pack.id, "rust-perf");
        assert_eq!(
            pack.description,
            "Optimize Rust allocations and hot loops safely."
        );
        assert!(pack.body.contains("Profile first"));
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

    #[test]
    fn progressive_catalog_hides_disabled_and_parses_live_skills_sh_json() {
        let tmp = temp_dir("qtr-skills-prog");
        let disabled = vec!["ui-ux-polish".to_string()];
        let enabled = enabled_skills(&tmp, &disabled);
        let catalog = format_skill_catalog_for_lead(&enabled, None, SkillRoutingMode::Auto);
        assert!(catalog.contains("security-audit:"));
        assert!(!catalog.contains("ui-ux-polish"));
        // Catalog must NEVER dump full body text into Lead prompt!
        assert!(catalog.len() < 1200, "catalog too large: {}", catalog.len());

        let sample_json = r#"{"query":"security","skills":[{"id":"firebase/agent-skills/firebase-security-rules-auditor","source":"firebase/agent-skills","skillId":"firebase-security-rules-auditor","name":"firebase-security-rules-auditor","installs":164496}]}"#;
        let hits = parse_online_skills_json(sample_json).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "firebase/agent-skills");
        assert_eq!(hits[0].installs, Some(164496));

        let raw_urls = resolve_github_skill_raw_urls(&hits[0].source, &hits[0].skill_id);
        assert!(raw_urls[0].starts_with("https://raw.githubusercontent.com/firebase/agent-skills/main/skills/firebase-security-rules-auditor/SKILL.md"));
        assert_eq!(percent_encode_query("react native"), "react+native");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scaffold_install_and_remove_work_safely() {
        let tmp = temp_dir("qtr-skills-crud");
        let path = scaffold_skill_template(
            &tmp,
            "my-custom-qa",
            "Custom QA checklist",
            SkillSource::User,
        )
        .unwrap();
        assert!(path.exists());
        let raw = fs::read_to_string(&path).unwrap();
        let pack = parse_skill_markdown_with_path(&raw, SkillSource::User, Some(path)).unwrap();
        let removed = remove_skill_file(&pack).unwrap();
        assert!(!removed.exists());

        let builtin = parse_skill_markdown(BUILTIN_SKILLS[0], SkillSource::BuiltIn).unwrap();
        assert!(remove_skill_file(&builtin).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }
}
