use std::io::{self, IsTerminal};
use std::path::Path;

use super::ask_owner_yes_no;
use crate::memory::RepoMemory;
use crate::ui::{Tone, Ui};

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
        match repo_memory.clear_on_disk(state_dir) {
            Ok(cleared) => ui.step_rust(
                "MEMORY",
                &format!(
                    "cleared {cleared} saved turn(s) & deleted memory.json (repo files, git & prefs untouched)"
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
