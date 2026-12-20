//! Tamper-evident SHA-256 hash-chained audit log (`audit.jsonl`, F-01).
//!
//! Pure-Rust FIPS 180-4 SHA-256 avoids adding external cryptographic dependencies.
//! Every event records `prev_hash` and `hash = sha256(prev_hash + "\n" + canonical_payload)`,
//! so modifying, deleting, or reordering any line breaks chain verification immediately.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{RunnerError, StopKind};
use crate::platform::{open_private_write, set_private_dir_permissions};
use crate::sanitize::{redact_secrets, sanitize_and_truncate};
use crate::ui::{Tone, Ui};

pub const AUDIT_FILE_NAME: &str = "audit.jsonl";
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEntry {
    pub seq: u64,
    pub ts_epoch_secs: u64,
    pub event: String,
    pub actor: String,
    pub detail: String,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub total_entries: usize,
    pub head_hash: String,
    pub valid: bool,
    pub error: Option<String>,
}

pub fn audit_path(state_dir: &Path) -> PathBuf {
    state_dir.join(AUDIT_FILE_NAME)
}

fn entry_hash(
    seq: u64,
    ts_epoch_secs: u64,
    event: &str,
    actor: &str,
    detail: &str,
    prev_hash: &str,
) -> String {
    // Length-prefix every variable-length field so embedded newlines cannot create ambiguity.
    let payload = format!(
        "{prev_hash}:{seq}:{ts_epoch_secs}:{}:{event}:{}:{actor}:{}:{detail}",
        event.len(),
        actor.len(),
        detail.len()
    );
    sha256_hex(payload.as_bytes())
}

/// Appends one secret-redacted, hash-chained entry to `<state_dir>/audit.jsonl` (`0600` on Unix).
/// Fails closed if the existing log cannot be parsed, preventing silent chain resets.
pub fn append_event(
    state_dir: &Path,
    event: &str,
    actor: &str,
    detail: &str,
) -> Result<AuditEntry, RunnerError> {
    fs::create_dir_all(state_dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("create audit state dir {}: {e}", state_dir.display()),
        )
    })?;
    set_private_dir_permissions(state_dir);

    let path = audit_path(state_dir);
    let existing = read_entries(&path)?;
    let (next_seq, prev_hash) = match existing.last() {
        Some(last) => (last.seq + 1, last.hash.clone()),
        None => (1, GENESIS_HASH.to_string()),
    };

    let clean_event = sanitize_and_truncate(&redact_secrets(event.trim()), 64);
    let clean_actor = sanitize_and_truncate(&redact_secrets(actor.trim()), 48);
    let clean_detail = sanitize_and_truncate(&redact_secrets(detail.trim()), 1024);
    let ts = now_epoch_secs();
    let hash = entry_hash(
        next_seq,
        ts,
        &clean_event,
        &clean_actor,
        &clean_detail,
        &prev_hash,
    );

    let entry = AuditEntry {
        seq: next_seq,
        ts_epoch_secs: ts,
        event: clean_event,
        actor: clean_actor,
        detail: clean_detail,
        prev_hash,
        hash,
    };
    let line = serde_json::to_string(&entry)
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("serialize audit entry: {e}")))?;

    let mut file = open_private_write(&path, false)
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("open audit log: {e}")))?;
    writeln!(file, "{line}")
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("write audit log: {e}")))?;
    let _ = file.flush();
    Ok(entry)
}

pub fn read_entries(path: &Path) -> Result<Vec<AuditEntry>, RunnerError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("read audit log {}: {e}", path.display()),
        )
    })?;
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: AuditEntry = serde_json::from_str(trimmed).map_err(|e| {
            RunnerError::new(
                StopKind::InvalidModelOutput,
                format!("audit line {} is invalid JSON: {e}", idx + 1),
            )
        })?;
        out.push(entry);
    }
    Ok(out)
}

/// Verifies full sequence continuity and cryptographic hash-chain integrity.
pub fn verify_chain(state_dir: &Path) -> VerifyOutcome {
    let path = audit_path(state_dir);
    let entries = match read_entries(&path) {
        Ok(e) => e,
        Err(err) => {
            return VerifyOutcome {
                total_entries: 0,
                head_hash: GENESIS_HASH.to_string(),
                valid: false,
                error: Some(err.message),
            };
        }
    };

    let mut expected_prev = GENESIS_HASH.to_string();
    for (idx, entry) in entries.iter().enumerate() {
        let expected_seq = (idx + 1) as u64;
        if entry.seq != expected_seq {
            return VerifyOutcome {
                total_entries: entries.len(),
                head_hash: expected_prev,
                valid: false,
                error: Some(format!(
                    "sequence gap at line {}: expected seq {expected_seq}, found {}",
                    idx + 1,
                    entry.seq
                )),
            };
        }
        if entry.prev_hash != expected_prev {
            return VerifyOutcome {
                total_entries: entries.len(),
                head_hash: expected_prev,
                valid: false,
                error: Some(format!(
                    "broken prev_hash link at seq {} (tampered or deleted entry)",
                    entry.seq
                )),
            };
        }
        let computed = entry_hash(
            entry.seq,
            entry.ts_epoch_secs,
            &entry.event,
            &entry.actor,
            &entry.detail,
            &entry.prev_hash,
        );
        if entry.hash != computed {
            return VerifyOutcome {
                total_entries: entries.len(),
                head_hash: expected_prev,
                valid: false,
                error: Some(format!(
                    "hash mismatch at seq {} (entry content was modified)",
                    entry.seq
                )),
            };
        }
        expected_prev = entry.hash.clone();
    }

    VerifyOutcome {
        total_entries: entries.len(),
        head_hash: expected_prev,
        valid: true,
        error: None,
    }
}

/// CLI handler for `qtr audit [verify|tail]`.
pub fn run_audit_command(
    state_dir: &Path,
    action: Option<&str>,
    ui: Ui,
) -> Result<(), RunnerError> {
    match action.unwrap_or("verify").to_ascii_lowercase().as_str() {
        "verify" => {
            let outcome = verify_chain(state_dir);
            let path = audit_path(state_dir);
            let mut lines = vec![
                format!("Log file:  {}", path.display()),
                format!("Entries:   {}", outcome.total_entries),
                format!("Head hash: {}", &outcome.head_hash[..16]),
            ];
            if outcome.valid {
                lines.push("Integrity: VERIFIED (chain intact)".to_string());
                ui.notice_card("AUDIT LOG · VERIFIED", &lines, Tone::Ok);
                Ok(())
            } else {
                lines.push(format!(
                    "Integrity: BROKEN — {}",
                    outcome.error.unwrap_or_default()
                ));
                ui.notice_card("AUDIT LOG · TAMPER DETECTED", &lines, Tone::Err);
                Err(RunnerError::new(
                    StopKind::PreflightFailed,
                    "audit log hash-chain verification failed",
                ))
            }
        }
        "tail" => {
            let entries = read_entries(&audit_path(state_dir))?;
            if entries.is_empty() {
                ui.notice_card(
                    "AUDIT LOG",
                    &["No audit entries recorded yet.".to_string()],
                    Tone::Info,
                );
                return Ok(());
            }
            let start = entries.len().saturating_sub(15);
            let lines: Vec<String> = entries[start..]
                .iter()
                .map(|e| {
                    format!(
                        "#{} [{}] ({}) {}  ·  {}",
                        e.seq,
                        e.event,
                        e.actor,
                        sanitize_and_truncate(&e.detail, 70),
                        &e.hash[..10]
                    )
                })
                .collect();
            ui.notice_card("AUDIT LOG · RECENT ENTRIES", &lines, Tone::Info);
            Ok(())
        }
        other => Err(RunnerError::new(
            StopKind::ConfigError,
            format!("unknown audit subcommand '{other}' (use: verify | tail)"),
        )),
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Pure-Rust FIPS 180-4 SHA-256 returning lowercase hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    #[allow(clippy::chunks_exact_to_as_chunks)]
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *word = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn audit_chain_verifies_redacts_and_detects_tampering() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-audit-test-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        let e1 = append_event(&dir, "milestone_start", "qtr", "M01 started").unwrap();
        let e2 = append_event(
            &dir,
            "secret_test",
            "dev",
            "api_key=sk-1234567890abcdef1234567890",
        )
        .unwrap();
        assert_eq!(e1.seq, 1);
        assert_eq!(e2.prev_hash, e1.hash);
        assert!(!e2.detail.contains("sk-1234567890"));
        assert!(verify_chain(&dir).valid);

        // Tamper with line 1 detail and verify the chain catches it immediately.
        let p = audit_path(&dir);
        let tampered = fs::read_to_string(&p)
            .unwrap()
            .replace("M01 started", "M99 forged");
        fs::write(&p, tampered).unwrap();
        let v = verify_chain(&dir);
        assert!(!v.valid);
        assert!(v.error.unwrap().contains("hash mismatch"));

        // Corrupted JSON must fail closed on append (never silently restart at seq=1).
        fs::write(&p, "{not valid json\n").unwrap();
        assert!(append_event(&dir, "after_corrupt", "qtr", "should fail").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn length_prefixed_hash_prevents_newline_field_smuggling() {
        let h1 = entry_hash(1, 100, "a", "b\nc", "d", GENESIS_HASH);
        let h2 = entry_hash(1, 100, "a\nb", "c", "d", GENESIS_HASH);
        assert_ne!(h1, h2);
    }
}
