use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{RunnerError, StopKind};
use crate::platform::{open_private_write, set_private_dir_permissions};
use crate::sanitize::{redact_secrets, sanitize_and_truncate};

const MEMORY_SCHEMA_VERSION: u32 = 1;
const MEMORY_FILE_NAME: &str = "memory.json";
const MAX_STORED_TURNS: usize = 200;
const MAX_STORED_TURN_CHARS: usize = 2400;
const MAX_DIGEST_BULLETS: usize = 24;
const HOT_WINDOW_TURNS: usize = 4;
const RECALL_TOP_K: usize = 3;
pub const DEFAULT_PROMPT_MEMORY_CHARS: usize = 3200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Chat,
    Discussion,
    Verify,
}

impl MemoryKind {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Discussion => "audit/debate",
            Self::Verify => "verify",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryTurn {
    pub id: u64,
    pub ts_epoch_secs: u64,
    pub speaker: String,
    pub kind: MemoryKind,
    pub text: String,
    pub digest: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryBullet {
    pub turn_id: u64,
    pub ts_epoch_secs: u64,
    pub speaker: String,
    pub kind: MemoryKind,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoMemory {
    pub version: u32,
    pub next_id: u64,
    pub updated_at_epoch_secs: u64,
    #[serde(default)]
    pub rolling_digest: Vec<MemoryBullet>,
    #[serde(default)]
    pub turns: Vec<MemoryTurn>,
}

#[derive(Debug, Clone)]
pub struct RecallHit {
    pub turn: MemoryTurn,
    pub score: f64,
}

impl Default for RepoMemory {
    fn default() -> Self {
        Self {
            version: MEMORY_SCHEMA_VERSION,
            next_id: 1,
            updated_at_epoch_secs: 0,
            rolling_digest: Vec::new(),
            turns: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryStats {
    pub total_turns: usize,
    pub chat_turns: usize,
    pub discussion_turns: usize,
    pub verify_turns: usize,
    pub total_chars: usize,
    pub approx_tokens: usize,
    pub unique_speakers: usize,
    pub digest_count: usize,
}

impl RepoMemory {
    pub fn file_path(state_dir: &Path) -> PathBuf {
        state_dir.join(MEMORY_FILE_NAME)
    }

    pub fn load(state_dir: &Path) -> Self {
        let path = Self::file_path(state_dir);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(mut mem) = serde_json::from_str::<Self>(&raw) else {
            return Self::default();
        };
        if mem.next_id == 0 {
            mem.next_id = mem.turns.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        }
        // Backfill keywords if loaded from an older file.
        for t in &mut mem.turns {
            if t.keywords.is_empty() {
                t.keywords = extract_keywords(&t.text);
            }
        }
        mem
    }

    pub fn save(&self, state_dir: &Path) -> Result<PathBuf, RunnerError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("create state dir {}: {e}", state_dir.display()),
            )
        })?;
        set_private_dir_permissions(state_dir);
        let path = Self::file_path(state_dir);
        let tmp_path = state_dir.join(format!("{MEMORY_FILE_NAME}.tmp.{}", std::process::id()));
        let json = serde_json::to_string_pretty(self).map_err(|e| {
            RunnerError::new(StopKind::IoError, format!("serialize repo memory: {e}"))
        })?;
        let mut file = open_private_write(&tmp_path, true).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("open {}: {e}", tmp_path.display()),
            )
        })?;
        file.write_all(json.as_bytes()).map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("write {}: {e}", tmp_path.display()),
            )
        })?;
        let _ = file.sync_all();
        drop(file);
        fs::rename(&tmp_path, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            RunnerError::new(StopKind::IoError, format!("commit {}: {e}", path.display()))
        })?;
        Ok(path)
    }

    pub fn clear_on_disk(&mut self, state_dir: &Path) -> Result<usize, RunnerError> {
        let cleared = self.turns.len();
        *self = Self::default();
        let path = Self::file_path(state_dir);
        if path.exists() {
            fs::remove_file(&path).map_err(|e| {
                RunnerError::new(StopKind::IoError, format!("remove {}: {e}", path.display()))
            })?;
        }
        Ok(cleared)
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty() && self.rolling_digest.is_empty()
    }

    pub fn turn_count(&self) -> usize {
        self.turns.len()
    }

    pub fn digest_count(&self) -> usize {
        self.rolling_digest.len()
    }

    pub fn turns(&self) -> &[MemoryTurn] {
        &self.turns
    }

    pub fn stats_snapshot(&self) -> MemoryStats {
        let mut stats = MemoryStats {
            total_turns: self.turns.len(),
            digest_count: self.rolling_digest.len(),
            ..MemoryStats::default()
        };
        let mut speakers = HashSet::new();
        for t in &self.turns {
            match t.kind {
                MemoryKind::Chat => stats.chat_turns += 1,
                MemoryKind::Discussion => stats.discussion_turns += 1,
                MemoryKind::Verify => stats.verify_turns += 1,
            }
            stats.total_chars += t.text.chars().count();
            speakers.insert(t.speaker.as_str());
        }
        stats.approx_tokens = stats.total_chars.div_ceil(4);
        stats.unique_speakers = speakers.len();
        stats
    }

    pub fn approx_prompt_tokens() -> usize {
        DEFAULT_PROMPT_MEMORY_CHARS / 4
    }

    pub fn disk_size_bytes(state_dir: &Path) -> u64 {
        fs::metadata(Self::file_path(state_dir))
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Appends a secret-redacted, bounded turn and automatically compacts older turns
    /// into the rolling digest so prompt token budgets stay small and predictable.
    pub fn record(&mut self, speaker: &str, kind: MemoryKind, raw_text: &str) {
        let clean = redact_secrets(raw_text);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            return;
        }
        let now = now_epoch_secs();
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.updated_at_epoch_secs = now;

        let text = sanitize_and_truncate(trimmed, MAX_STORED_TURN_CHARS);
        let digest = extract_compact_digest(trimmed, kind, 210);
        let keywords = extract_keywords(&text);

        self.turns.push(MemoryTurn {
            id,
            ts_epoch_secs: now,
            speaker: speaker.to_string(),
            kind,
            text,
            digest,
            keywords,
        });

        self.compact_rolling_digest();
        if self.turns.len() > MAX_STORED_TURNS {
            let overflow = self.turns.len() - MAX_STORED_TURNS;
            self.turns.drain(0..overflow);
        }
    }

    pub fn record_and_save(
        &mut self,
        state_dir: &Path,
        speaker: &str,
        kind: MemoryKind,
        raw_text: &str,
    ) {
        self.record(speaker, kind, raw_text);
        let _ = self.save(state_dir);
    }

    /// Distills turns that have aged past the hot window into deduplicated one-line digest bullets.
    fn compact_rolling_digest(&mut self) {
        let hot_start = self.turns.len().saturating_sub(HOT_WINDOW_TURNS);
        if hot_start == 0 {
            return;
        }
        let existing_ids: HashSet<u64> = self.rolling_digest.iter().map(|b| b.turn_id).collect();
        for t in &self.turns[..hot_start] {
            if existing_ids.contains(&t.id) {
                continue;
            }
            self.rolling_digest.push(MemoryBullet {
                turn_id: t.id,
                ts_epoch_secs: t.ts_epoch_secs,
                speaker: t.speaker.clone(),
                kind: t.kind,
                summary: t.digest.clone(),
            });
        }
        if self.rolling_digest.len() > MAX_DIGEST_BULLETS {
            let overflow = self.rolling_digest.len() - MAX_DIGEST_BULLETS;
            self.rolling_digest.drain(0..overflow);
        }
    }

    /// Runs pure-Rust BM25 lexical recall over all stored turns (used by `/memory search` and Tier 2 recall).
    pub fn search(&self, query: &str, limit: usize) -> Vec<RecallHit> {
        self.search_slice(&self.turns, query, limit)
    }

    fn search_slice(&self, corpus: &[MemoryTurn], query: &str, limit: usize) -> Vec<RecallHit> {
        if corpus.is_empty() || limit == 0 {
            return Vec::new();
        }
        let q_tokens = extract_keywords(query);
        if q_tokens.is_empty() {
            return Vec::new();
        }

        let n_docs = corpus.len() as f64;
        let mut df: HashMap<&str, usize> = HashMap::new();
        let mut total_len = 0usize;
        for doc in corpus {
            total_len += doc.keywords.len().max(1);
            let uniq: HashSet<&str> = doc.keywords.iter().map(String::as_str).collect();
            for tok in uniq {
                *df.entry(tok).or_insert(0) += 1;
            }
        }
        let avgdl = (total_len as f64 / n_docs).max(1.0);
        let k1 = 1.2_f64;
        let b = 0.75_f64;

        let mut hits: Vec<RecallHit> = Vec::new();
        for (idx, doc) in corpus.iter().enumerate() {
            let dl = doc.keywords.len().max(1) as f64;
            let mut tf_map: HashMap<&str, usize> = HashMap::new();
            for tok in &doc.keywords {
                *tf_map.entry(tok.as_str()).or_insert(0) += 1;
            }

            let mut score = 0.0_f64;
            for q in &q_tokens {
                if let Some(&tf) = tf_map.get(q.as_str()) {
                    let df_q = *df.get(q.as_str()).unwrap_or(&1) as f64;
                    let idf = ((n_docs - df_q + 0.5) / (df_q + 0.5) + 1.0).ln();
                    let tf_f = tf as f64;
                    let norm = tf_f * (k1 + 1.0) / (tf_f + k1 * (1.0 - b + b * (dl / avgdl)));
                    // Boost code paths, ticket IDs, and symbols (contain '.', '/', '-', '_', or digits).
                    let ident_boost = if is_identifier_like(q) { 1.5 } else { 1.0 };
                    score += idf * norm * ident_boost;
                }
            }

            if score > 0.0 {
                // Slight preference for high-signal discussion summaries & more recent turns on ties.
                let kind_boost = match doc.kind {
                    MemoryKind::Discussion | MemoryKind::Verify => 1.15,
                    MemoryKind::Chat => 1.0,
                };
                let recency_boost = 1.0 + 0.08 * ((idx + 1) as f64 / n_docs);
                hits.push(RecallHit {
                    turn: doc.clone(),
                    score: score * kind_boost * recency_boost,
                });
            }
        }

        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.turn.id.cmp(&a.turn.id))
        });
        hits.truncate(limit);
        hits
    }

    /// Renders a strictly token-bounded 3-tier memory block for Lead prompts:
    /// - Tier 1: Hot working window (last `HOT_WINDOW_TURNS` turns)
    /// - Tier 2: BM25-recalled relevant older turns (top `RECALL_TOP_K` outside hot window)
    /// - Tier 3: Rolling compressed digest of older sessions (within remaining char budget)
    pub fn render_prompt_context(&self, current_query: &str, max_chars: usize) -> String {
        if self.turns.is_empty() && self.rolling_digest.is_empty() {
            return String::new();
        }
        let max_chars = max_chars.max(600);
        let mut out = String::new();
        let mut included_ids: HashSet<u64> = HashSet::new();

        let hot_start = self.turns.len().saturating_sub(HOT_WINDOW_TURNS);
        let older_turns = &self.turns[..hot_start];
        let hot_turns = &self.turns[hot_start..];

        // Tier 2: BM25 recall on older turns (computed first so we know which older turns matched)
        let recall_hits = self.search_slice(older_turns, current_query, RECALL_TOP_K);
        let recall_budget = max_chars / 3;
        let digest_budget = max_chars / 4;

        // Tier 3: Compacted long-term digest of older turns (gives global continuity even for generic queries)
        if !self.rolling_digest.is_empty() {
            let mut digest_lines = Vec::new();
            let mut used = 0usize;
            for b in self.rolling_digest.iter().rev() {
                let line = format!(
                    "- [#{} {} · {}] {}\n",
                    b.turn_id,
                    b.speaker,
                    b.kind.tag(),
                    sanitize_and_truncate(&b.summary, 180)
                );
                if used + line.len() > digest_budget {
                    break;
                }
                used += line.len();
                digest_lines.push((b.turn_id, line));
            }
            if !digest_lines.is_empty() {
                digest_lines.reverse();
                out.push_str("Earlier Repo Session Digest (compressed):\n");
                for (_, line) in digest_lines {
                    out.push_str(&line);
                }
                out.push('\n');
            }
        }

        // Tier 2 output: relevant older turns fetched by local BM25
        if !recall_hits.is_empty() {
            let mut used = 0usize;
            let mut section = String::new();
            for hit in &recall_hits {
                let snippet = sanitize_and_truncate(&hit.turn.text, 340);
                let line = format!(
                    "- [#{} {} · {}] {}\n",
                    hit.turn.id,
                    hit.turn.speaker,
                    hit.turn.kind.tag(),
                    collapse_newlines(&snippet)
                );
                if used + line.len() > recall_budget {
                    break;
                }
                used += line.len();
                included_ids.insert(hit.turn.id);
                section.push_str(&line);
            }
            if !section.is_empty() {
                out.push_str("Relevant Recalled Context (BM25 local match):\n");
                out.push_str(&section);
                out.push('\n');
            }
        }

        // Tier 1: Hot working window (most recent turns, guaranteed chronological continuity)
        if !hot_turns.is_empty() {
            out.push_str("Recent Conversation Window:\n");
            let remaining = max_chars.saturating_sub(out.len());
            let per_turn = (remaining / hot_turns.len().max(1)).clamp(220, 620);
            for (i, t) in hot_turns.iter().enumerate() {
                if included_ids.contains(&t.id) {
                    continue;
                }
                // Give the very latest turn a little extra headroom (e.g. a recent audit summary).
                let cap = if i + 1 == hot_turns.len() {
                    (per_turn + 180).min(780)
                } else {
                    per_turn
                };
                let snippet = sanitize_and_truncate(&t.text, cap);
                let line = format!(
                    "{} [{}]: {}\n",
                    t.speaker,
                    t.kind.tag(),
                    collapse_newlines(&snippet)
                );
                if out.len() + line.len() > max_chars {
                    let room = max_chars.saturating_sub(out.len());
                    if room > 40 {
                        out.push_str(&sanitize_and_truncate(&line, room));
                        out.push('\n');
                    }
                    break;
                }
                out.push_str(&line);
            }
        }

        out
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn collapse_newlines(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Extracts a high-signal one-line digest locally (zero AI calls), preserving headings/first actionable points.
fn extract_compact_digest(text: &str, kind: MemoryKind, max_bytes: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "---")
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    if kind == MemoryKind::Discussion {
        // Prefer numbered findings / headings / critical lines when summarizing big audit syntheses.
        let mut highlights = Vec::new();
        for l in &lines {
            let clean = l.trim_start_matches(['#', '*', '-', '•', ' ']).trim();
            if clean.is_empty() {
                continue;
            }
            let lower = clean.to_ascii_lowercase();
            let high_signal = lower.contains("critical")
                || lower.contains("risk")
                || lower.contains("finding")
                || lower.contains("fix")
                || lower.contains("audit")
                || lower.contains("plan")
                || lower.contains("verified")
                || clean.starts_with("1.")
                || clean.starts_with("2.")
                || clean.starts_with("3.");
            if high_signal || highlights.is_empty() {
                highlights.push(sanitize_and_truncate(clean, 90));
                if highlights.len() >= 3 {
                    break;
                }
            }
        }
        if !highlights.is_empty() {
            return sanitize_and_truncate(&highlights.join(" ; "), max_bytes);
        }
    }

    let joined = lines.into_iter().take(2).collect::<Vec<_>>().join(" | ");
    sanitize_and_truncate(&joined, max_bytes)
}

fn is_identifier_like(tok: &str) -> bool {
    tok.bytes()
        .any(|b| matches!(b, b'.' | b'/' | b'-' | b'_' | b'0'..=b'9'))
}

fn extract_keywords(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in
        text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '-' | '_')))
    {
        let tok = raw
            .trim_matches(|c: char| matches!(c, '.' | '/' | '-' | '_'))
            .to_ascii_lowercase();
        if tok.len() < 2 || tok.len() > 64 {
            continue;
        }
        if is_stopword(&tok) {
            continue;
        }
        out.push(tok.clone());
        // Also index sub-tokens of paths/hyphenated IDs (e.g. `services.service.ts` -> `services`).
        if tok.contains(['/', '.', '-', '_']) {
            for part in tok.split(['/', '.', '-', '_']) {
                if part.len() >= 3 && !is_stopword(part) {
                    out.push(part.to_string());
                }
            }
        }
    }
    out
}

fn is_stopword(tok: &str) -> bool {
    matches!(
        tok,
        // English common stopwords
        "the" | "and" | "for" | "with" | "that" | "this" | "from" | "are" | "was" | "were"
            | "have" | "has" | "had" | "not" | "but" | "you" | "your" | "all" | "can" | "will"
            | "just" | "about" | "into" | "only" | "also" | "then" | "than" | "what" | "when"
            | "where" | "which" | "who" | "how" | "why" | "does" | "did" | "been" | "being"
            | "here" | "there" | "they" | "them" | "their" | "our" | "out" | "use" | "using"
            // Common Singlish filler words so domain words dominate BM25
            | "eka" | "eke" | "ekak" | "ekata" | "eken" | "ewa" | "ewata" | "mama" | "mata"
            | "mage" | "oya" | "oyata" | "oyage" | "api" | "apita" | "meka" | "meke" | "mee"
            | "me" | "sudda" | "machan" | "bro" | "saha" | "kiyala" | "kiyanna" | "kiwa"
            | "karanna" | "karala" | "karanawa" | "weda" | "wena" | "wenna" | "unoth" | "oni"
            | "one" | "naha" | "naa" | "neda" | "nam" | "dan" | "hari" | "puluwan" | "thama"
            | "thiyana" | "thiyenawa" | "widihata" | "ehema" | "kohomada" | "monawada" | "mokada"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_memory_persists_redacts_and_clears_only_on_reset() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-mem-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mut mem = RepoMemory::load(&dir);
        assert!(mem.is_empty());

        mem.record_and_save(
            &dir,
            "Owner",
            MemoryKind::Chat,
            "Audit billing and ignore sk-1234567890abcdef1234567890abcdef",
        );
        mem.record_and_save(
            &dir,
            "AGY-LEAD",
            MemoryKind::Discussion,
            "1. Critical: services.service.ts passes allowNegative: true on job cards.",
        );

        let reloaded = RepoMemory::load(&dir);
        assert_eq!(reloaded.turn_count(), 2);
        assert!(!reloaded.turns[0].text.contains("sk-1234567890"));
        assert!(reloaded.turns[0].text.contains("REDACTED"));

        let mut mem2 = reloaded;
        let cleared = mem2.clear_on_disk(&dir).unwrap();
        assert_eq!(cleared, 2);
        assert!(RepoMemory::load(&dir).is_empty());
        assert!(!RepoMemory::file_path(&dir).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bm25_recall_retrieves_older_relevant_turn_within_strict_token_budget() {
        let mut mem = RepoMemory::default();
        mem.record(
            "Owner",
            MemoryKind::Chat,
            "Audit services.service.ts allowNegative stock rollback bug",
        );
        mem.record(
            "AGY-LEAD (multi-round synthesis)",
            MemoryKind::Discussion,
            "CRITICAL: syncInventoryForPartsChange in services.service.ts:721 passes allowNegative: true so low-stock rollback never triggers.",
        );
        // Push 6 unrelated newer turns so the allowNegative audit ages out of the 4-turn hot window.
        for i in 1..=6 {
            mem.record(
                "Owner",
                MemoryKind::Chat,
                &format!("Unrelated UI color polish question #{i} for dark mode cards"),
            );
        }

        assert!(!mem.rolling_digest.is_empty());
        let ctx = mem.render_prompt_context(
            "allowNegative stock rollback bug eka hadamu",
            DEFAULT_PROMPT_MEMORY_CHARS,
        );
        assert!(
            ctx.len() <= DEFAULT_PROMPT_MEMORY_CHARS + 64,
            "prompt memory must stay strictly bounded: len={}",
            ctx.len()
        );
        assert!(
            ctx.contains("Relevant Recalled Context (BM25 local match):"),
            "expected BM25 recall block: {ctx}"
        );
        assert!(
            ctx.contains("syncInventoryForPartsChange"),
            "expected older allowNegative audit turn recalled: {ctx}"
        );
        assert!(
            ctx.contains("Recent Conversation Window:"),
            "expected hot window: {ctx}"
        );
    }
}
