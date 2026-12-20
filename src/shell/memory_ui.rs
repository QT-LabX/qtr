use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use super::ask_owner_yes_no;
use crate::memory::RepoMemory;
use crate::platform::{open_private_write, set_private_dir_permissions};
use crate::sanitize::redact_secrets;
use crate::ui::{Tone, Ui};

const HISTORY_FILE_NAME: &str = "history.json";
const MAX_HISTORY_ENTRIES: usize = 100;

pub(super) fn input_history_path(state_dir: &Path) -> PathBuf {
    state_dir.join(HISTORY_FILE_NAME)
}

/// Restores prior Up/Down arrow command & prompt history for this repository.
pub(super) fn load_input_history(state_dir: &Path) -> Vec<String> {
    let path = input_history_path(state_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default()
}

/// Saves secret-redacted Up/Down arrow input history (`0600` on Unix, capped at 100 entries).
pub(super) fn save_input_history(state_dir: &Path, history: &[String]) {
    if history.is_empty() {
        return;
    }
    if fs::create_dir_all(state_dir).is_err() {
        return;
    }
    set_private_dir_permissions(state_dir);
    let start = history.len().saturating_sub(MAX_HISTORY_ENTRIES);
    let cleaned: Vec<String> = history[start..].iter().map(|s| redact_secrets(s)).collect();
    let Ok(json) = serde_json::to_string_pretty(&cleaned) else {
        return;
    };
    let path = input_history_path(state_dir);
    let tmp = state_dir.join(format!(".{HISTORY_FILE_NAME}.tmp.{}", std::process::id()));
    if let Ok(mut file) = open_private_write(&tmp, true)
        && file.write_all(json.as_bytes()).is_ok()
    {
        let _ = file.sync_all();
        drop(file);
        let _ = fs::rename(&tmp, &path);
    }
}

pub(super) fn clear_input_history(state_dir: &Path) {
    let path = input_history_path(state_dir);
    if path.exists() {
        let _ = fs::remove_file(path);
    }
}

pub(super) fn handle_stats_command(
    repo_memory: &RepoMemory,
    state_dir: &Path,
    history_len: usize,
    ui: Ui,
) {
    let ms = repo_memory.stats_snapshot();
    let disk_bytes = RepoMemory::disk_size_bytes(state_dir);
    let audit_path = crate::audit::audit_path(state_dir);
    let (audit_line, audit_breakdown) = if audit_path.exists() {
        let check = crate::audit::verify_chain(state_dir);
        let entries = crate::audit::read_entries(&audit_path).unwrap_or_default();
        let mut actors = std::collections::BTreeMap::<String, usize>::new();
        for e in &entries {
            if !e.actor.is_empty() {
                *actors.entry(e.actor.clone()).or_default() += 1;
            }
        }
        let breakdown = if actors.is_empty() {
            "none recorded yet".to_string()
        } else {
            actors
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let status = if check.valid { "VALID" } else { "TAMPERED" };
        (
            format!("{} event(s) · chain={status}", entries.len()),
            breakdown,
        )
    } else {
        ("0 events (no audit.jsonl yet)".to_string(), "—".to_string())
    };
    let lines = vec![
        format!(
            "Memory:    {} turn(s) · {} digest(s) · ~{} tok · {} B",
            ms.total_turns, ms.digest_count, ms.approx_tokens, disk_bytes
        ),
        format!(
            "Breakdown: chat={} · audit/debate={} · verify={} · speakers={}",
            ms.chat_turns, ms.discussion_turns, ms.verify_turns, ms.unique_speakers
        ),
        format!("History:   {history_len} saved prompt(s)"),
        format!("Audit Log: {audit_line}"),
        format!("Actors:    {audit_breakdown}"),
        "Tip:       Read-only local summary (use /limit for live account quota).".to_string(),
    ];
    ui.notice_card("LOCAL STATS & TELEMETRY · QT LabX", &lines, Tone::Info);
}

pub(super) fn render_session_export_md(
    worktree: &Path,
    repo_memory: &RepoMemory,
    history_len: usize,
) -> String {
    let ms = repo_memory.stats_snapshot();
    let mut md = format!(
        "# QTR Session Export\n\n\
- **Workspace:** `{}`\n\
- **QTR Version:** `{}`\n\
- **Turns:** {} (chat={}, audit/debate={}, verify={})\n\
- **Approx Stored Tokens:** ~{}\n\
- **Saved Input Prompts:** {}\n\n---\n\n## Conversation & Audit Log\n\n",
        worktree.display(),
        env!("CARGO_PKG_VERSION"),
        ms.total_turns,
        ms.chat_turns,
        ms.discussion_turns,
        ms.verify_turns,
        ms.approx_tokens,
        history_len
    );
    if repo_memory.turns().is_empty() {
        md.push_str("_(No recorded turns yet.)_\n");
    } else {
        for t in repo_memory.turns() {
            md.push_str(&format!(
                "### #{} · {} `{}`\n\n{}\n\n",
                t.id,
                t.speaker,
                t.kind.tag(),
                redact_secrets(&t.text)
            ));
        }
    }
    md
}

pub(super) fn handle_export_command(
    worktree: &Path,
    state_dir: &Path,
    repo_memory: &RepoMemory,
    history_len: usize,
    arg_rest: &str,
    ui: Ui,
) {
    let md = render_session_export_md(worktree, repo_memory, history_len);
    let out_path = if arg_rest.trim().is_empty() {
        let dir = state_dir.join("exports");
        if let Err(e) = fs::create_dir_all(&dir) {
            ui.step_rust(
                "EXPORT",
                &format!("failed to create export dir: {e}"),
                false,
            );
            return;
        }
        set_private_dir_permissions(&dir);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        dir.join(format!("qtr-session-{ts}.md"))
    } else {
        let name = arg_rest.trim();
        // Keep exports strictly inside state_dir/exports when user supplies a filename.
        let safe_name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        let file = if safe_name.is_empty() || safe_name.contains("..") {
            ui.step_rust(
                "EXPORT",
                "invalid filename (use simple letters/numbers, e.g. `/export audit.md`)",
                false,
            );
            return;
        } else if safe_name.ends_with(".md") {
            safe_name
        } else {
            format!("{safe_name}.md")
        };
        let dir = state_dir.join("exports");
        if let Err(e) = fs::create_dir_all(&dir) {
            ui.step_rust(
                "EXPORT",
                &format!("failed to create export dir: {e}"),
                false,
            );
            return;
        }
        set_private_dir_permissions(&dir);
        dir.join(file)
    };

    match open_private_write(&out_path, true).and_then(|mut f| f.write_all(md.as_bytes())) {
        Ok(()) => ui.step_rust(
            "EXPORT",
            &format!(
                "saved {} turn(s) (secret-redacted) to `{}`",
                repo_memory.turn_count(),
                out_path.display()
            ),
            true,
        ),
        Err(e) => ui.step_rust("EXPORT", &format!("failed to write export: {e}"), false),
    }
}

pub(super) fn handle_memory_reset(
    repo_memory: &mut RepoMemory,
    state_dir: &Path,
    arg_rest: &str,
    ui: Ui,
) {
    let msg_count = repo_memory.turn_count();
    let digest_count = repo_memory.digest_count();
    let path = RepoMemory::file_path(state_dir);
    if msg_count == 0 && digest_count == 0 && !path.exists() {
        ui.step_rust(
            "MEMORY",
            "saved repo memory is already empty (repo files, git & saved prefs untouched)",
            true,
        );
        return;
    }

    let force = matches!(
        arg_rest.to_ascii_lowercase().as_str(),
        "yes" | "y" | "force"
    );
    let proceed = if force || !io::stdin().is_terminal() {
        true
    } else {
        ui.notice_card(
            "CONFIRM /reset — FORGET REPO MEMORY",
            &[
                format!(
                    "Deletes: {msg_count} saved turn(s) & {digest_count} rolling digest item(s) in `{}` so the AI forgets prior sessions.",
                    path.display()
                ),
                "Safe (untouched): your code files, Git commits, roadmap.toml, checkpoints, and preferences.toml."
                    .to_string(),
                "Tip: normal /quit keeps memory automatically; only /reset forgets it.".to_string(),
            ],
            Tone::Info,
        );
        ask_owner_yes_no("Clear saved repo memory permanently? [y/N]: ")
    };

    if proceed {
        clear_input_history(state_dir);
        match repo_memory.clear_on_disk(state_dir) {
            Ok(cleared) => ui.step_rust(
                "MEMORY",
                &format!(
                    "cleared {cleared} saved turn(s) & deleted memory.json + history.json (repo files, git & prefs untouched)"
                ),
                true,
            ),
            Err(e) => println!("  {} {}", ui.red("✕"), e),
        }
    } else {
        ui.step_rust("MEMORY", "cancelled — saved repo memory kept", true);
    }
}

pub(super) fn handle_memory_command(
    repo_memory: &mut RepoMemory,
    state_dir: &Path,
    arg_rest: &str,
    ui: Ui,
) {
    let mut parts = arg_rest.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_ascii_lowercase();
    let query = parts.next().map(str::trim).unwrap_or("");

    match sub.as_str() {
        "clear" | "reset" => handle_memory_reset(repo_memory, state_dir, query, ui),
        "search" | "find" | "recall" => {
            if query.is_empty() {
                println!(
                    "  {} usage: /memory search <keyword or topic>",
                    ui.muted("memory:")
                );
                return;
            }
            let hits = repo_memory.search(query, 5);
            if hits.is_empty() {
                ui.step_rust("MEMORY", &format!("no BM25 matches for '{query}'"), false);
            } else {
                let lines: Vec<String> = hits
                    .iter()
                    .map(|h| {
                        format!(
                            "[#{} · score {:.2} · {} · {}] {}",
                            h.turn.id,
                            h.score,
                            h.turn.speaker,
                            h.turn.kind.tag(),
                            h.turn.digest
                        )
                    })
                    .collect();
                ui.notice_card(
                    &format!("QTR MEMORY · BM25 RECALL FOR '{query}'"),
                    &lines,
                    Tone::Info,
                );
            }
        }
        _ => {
            let path = RepoMemory::file_path(state_dir);
            let bytes = RepoMemory::disk_size_bytes(state_dir);
            let mut lines = vec![
                format!("Store:   {} ({bytes} bytes, mode 0600)", path.display()),
                format!(
                    "Saved:   {} turn(s) · {} compressed digest bullet(s)",
                    repo_memory.turn_count(),
                    repo_memory.digest_count()
                ),
                format!(
                    "Engine:  3-Tier Local Rust (Hot Window=4 + BM25 Top-3 + Rolling Digest · strict cap ~{} tok/prompt, 0 extra LLM calls)",
                    RepoMemory::approx_prompt_tokens()
                ),
            ];
            if repo_memory.turns.is_empty() {
                lines.push(
                    "Status:  empty — chat or run /discuss and QTR will remember across restarts."
                        .to_string(),
                );
            } else {
                lines.push("Recent highlights:".to_string());
                for t in repo_memory.turns.iter().rev().take(5).rev() {
                    lines.push(format!(
                        "  #{} [{} · {}] {}",
                        t.id,
                        t.speaker,
                        t.kind.tag(),
                        t.digest
                    ));
                }
            }
            lines.push("Commands: /memory search <topic>  |  /reset (forget memory)".to_string());
            ui.notice_card("QTR REPO MEMORY · TIERED BM25", &lines, Tone::Info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_history_persists_redacts_caps_and_clears() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-history-test-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        let mut items: Vec<String> = (0..105).map(|i| format!("cmd {i}")).collect();
        items.push("api_key=sk-1234567890abcdef1234567890".to_string());
        save_input_history(&dir, &items);

        let loaded = load_input_history(&dir);
        assert_eq!(loaded.len(), MAX_HISTORY_ENTRIES);
        assert!(!loaded.last().unwrap().contains("sk-1234567890"));
        assert!(loaded.last().unwrap().contains("REDACTED"));

        clear_input_history(&dir);
        assert!(load_input_history(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_and_export_markdown_include_turns_and_redact_secrets() {
        let mut mem = RepoMemory::default();
        mem.record("Owner", crate::memory::MemoryKind::Chat, "Audit the repo");
        mem.record(
            "AGY-LEAD",
            crate::memory::MemoryKind::Discussion,
            "Found secret token=sk-1234567890abcdef1234567890",
        );
        let st = mem.stats_snapshot();
        assert_eq!(st.total_turns, 2);
        assert_eq!(st.chat_turns, 1);
        assert_eq!(st.discussion_turns, 1);
        assert_eq!(st.unique_speakers, 2);

        let md = render_session_export_md(Path::new("/tmp/demo"), &mem, 5);
        assert!(md.contains("# QTR Session Export"));
        assert!(md.contains("Audit the repo"));
        assert!(!md.contains("sk-1234567890"));
        assert!(md.contains("REDACTED"));
    }
}
