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
}
