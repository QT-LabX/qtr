use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::cli::CliArgs;
use crate::config::{Config, EngineMode, EnginePreferences};
use crate::detect::detect_project_stack;
use crate::error::RunnerError;
use crate::git::verify_preflight;
use crate::limits::fetch_agy_quota;
use crate::plan::resolve_worktree_and_branch;
use crate::process::probe_cli_version;
use crate::skills::discover_skills;
use crate::state::{Checkpoint, MilestoneLedger, find_latest_checkpoint};
use crate::ui::{Tone, Ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoctorLevel {
    Ok,
    Warn,
    Fail,
}

struct DoctorRow {
    level: DoctorLevel,
    area: String,
    detail: String,
}

/// Runs a zero-model-call diagnostic across CLIs, engine mode, Git state, locks,
/// toolchains, settings files, skills, ledger/checkpoints, and optional live AGY quota.
pub fn run_doctor(args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let (worktree, branch, state_dir) = resolve_worktree_and_branch(args)?;
    let cfg_opt = args
        .config
        .clone()
        .or_else(|| {
            let local = worktree.join("qtr.toml");
            if local.exists() {
                Some(local)
            } else {
                let rm = state_dir.join("roadmap.toml");
                rm.exists().then_some(rm)
            }
        })
        .and_then(|p| Config::load(&p).ok());

    let prefs = EnginePreferences::load(&state_dir);
    let active_mode = match args.engine {
        Some(ref raw) => EngineMode::parse_str(raw)?,
        None if args.no_codex => EngineMode::NoCodex,
        None => cfg_opt
            .as_ref()
            .map(|c| c.engine.mode)
            .or_else(|| prefs.as_ref().and_then(|p| p.mode))
            .unwrap_or(EngineMode::Dual),
    };

    let codex_bin = args
        .codex_bin
        .as_deref()
        .or_else(|| cfg_opt.as_ref().map(|c| c.codex.bin.as_str()))
        .unwrap_or("codex");
    let agy_bin = args
        .agy_bin
        .as_deref()
        .or_else(|| cfg_opt.as_ref().map(|c| c.agy.bin.as_str()))
        .unwrap_or("agy");
    let claude_bin = args
        .claude_bin
        .as_deref()
        .or_else(|| cfg_opt.as_ref().map(|c| c.claude.bin.as_str()))
        .unwrap_or("claude");
    let gemini_bin = args
        .gemini_bin
        .as_deref()
        .or_else(|| cfg_opt.as_ref().map(|c| c.gemini.bin.as_str()))
        .unwrap_or("gemini");

    let mut rows = Vec::new();

    // 1. CLI probes (all known AI CLIs)
    let codex_probe = probe_cli_version(codex_bin);
    let agy_probe = probe_cli_version(agy_bin);
    let claude_probe = probe_cli_version(claude_bin);
    let gemini_probe = probe_cli_version(gemini_bin);
    match active_mode {
        EngineMode::Dual => {
            rows.push(if codex_probe.available {
                DoctorRow {
                    level: DoctorLevel::Ok,
                    area: "codex CLI".to_string(),
                    detail: codex_probe
                        .version
                        .clone()
                        .unwrap_or_else(|| "found".to_string()),
                }
            } else {
                DoctorRow {
                    level: DoctorLevel::Fail,
                    area: "codex CLI".to_string(),
                    detail: format!(
                        "missing ({}); switch to `--engine agy-solo` or install codex",
                        codex_probe.detail.as_deref().unwrap_or("not found")
                    ),
                }
            });
        }
        EngineMode::AgySolo | EngineMode::NoCodex => {
            rows.push(DoctorRow {
                level: DoctorLevel::Ok,
                area: "codex CLI".to_string(),
                detail: if codex_probe.available {
                    format!(
                        "{} (not required in {})",
                        codex_probe.version.as_deref().unwrap_or("found"),
                        active_mode.as_str()
                    )
                } else {
                    format!("not installed (not required in {})", active_mode.as_str())
                },
            });
        }
    }
    rows.push(if agy_probe.available {
        DoctorRow {
            level: DoctorLevel::Ok,
            area: "agy CLI".to_string(),
            detail: agy_probe
                .version
                .clone()
                .unwrap_or_else(|| "found".to_string()),
        }
    } else {
        DoctorRow {
            level: DoctorLevel::Fail,
            area: "agy CLI".to_string(),
            detail: format!(
                "missing ({})",
                agy_probe.detail.as_deref().unwrap_or("not found")
            ),
        }
    });

    rows.push(DoctorRow {
        level: DoctorLevel::Ok,
        area: "optional CLIs".to_string(),
        detail: format!(
            "claude: {} · gemini: {}",
            if claude_probe.available {
                claude_probe.version.as_deref().unwrap_or("ready")
            } else {
                "not installed"
            },
            if gemini_probe.available {
                gemini_probe.version.as_deref().unwrap_or("ready")
            } else {
                "not installed"
            },
        ),
    });

    // 2. Git preflight
    match verify_preflight(&worktree, &branch) {
        Ok(snap) => rows.push(DoctorRow {
            level: DoctorLevel::Ok,
            area: "git worktree".to_string(),
            detail: format!(
                "clean on '{}' (HEAD {})",
                snap.branch,
                &snap.head_commit[..snap.head_commit.len().min(8)]
            ),
        }),
        Err(e) => rows.push(DoctorRow {
            level: DoctorLevel::Warn,
            area: "git worktree".to_string(),
            detail: e.message,
        }),
    }

    // 3. Worktree locks (with PID liveness) + optional `--fix` reclaim of confirmed-stale locks
    if args.fix {
        for (path, pid) in crate::state::reclaim_stale_locks(&state_dir) {
            rows.push(DoctorRow {
                level: DoctorLevel::Ok,
                area: "fix: stale lock".to_string(),
                detail: format!(
                    "removed {} (holder pid {pid} was not running)",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("lock")
                ),
            });
        }
        if let Some(row) = repair_corrupt_preferences(&state_dir) {
            rows.push(row);
        }
    }
    let locks = crate::state::list_locks(&state_dir);
    if locks.is_empty() {
        rows.push(DoctorRow {
            level: DoctorLevel::Ok,
            area: "worktree lock".to_string(),
            detail: "no active/stale locks".to_string(),
        });
    } else {
        for (path, verdict, pid) in locks {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("lock")
                .to_string();
            let (level, detail) = match (verdict, pid) {
                (crate::state::LockVerdict::Live, Some(p)) => (
                    DoctorLevel::Warn,
                    format!("{name}: held by running pid {p} (another qtr run is active)"),
                ),
                (crate::state::LockVerdict::Stale, Some(p)) => (
                    DoctorLevel::Warn,
                    format!("{name}: STALE (pid {p} not running) — run `qtr doctor --fix`"),
                ),
                _ => (
                    DoctorLevel::Warn,
                    format!("{name}: holder unknown — inspect manually before removing"),
                ),
            };
            rows.push(DoctorRow {
                level,
                area: "worktree lock".to_string(),
                detail,
            });
        }
    }

    // 3b. Policy-as-code & tamper-evident audit log status
    match crate::policy::load_policy(&worktree) {
        Ok(Some(policy)) => rows.push(DoctorRow {
            level: DoctorLevel::Ok,
            area: "policy".to_string(),
            detail: format!(
                "qtr.policy.toml valid (forbidden_paths={}, require_checks={})",
                policy.forbidden_paths.len(),
                policy.require_checks
            ),
        }),
        Ok(None) => {}
        Err(e) => rows.push(DoctorRow {
            level: DoctorLevel::Fail,
            area: "policy".to_string(),
            detail: e.message,
        }),
    }
    let audit_outcome = crate::audit::verify_chain(&state_dir);
    if audit_outcome.total_entries > 0 || !audit_outcome.valid {
        rows.push(DoctorRow {
            level: if audit_outcome.valid {
                DoctorLevel::Ok
            } else {
                DoctorLevel::Fail
            },
            area: "audit chain".to_string(),
            detail: if audit_outcome.valid {
                format!("VERIFIED ({} entries)", audit_outcome.total_entries)
            } else {
                format!("BROKEN: {}", audit_outcome.error.unwrap_or_default())
            },
        });
    }

    // 4. Settings files validation
    if let Some(ref cfg) = cfg_opt {
        for (label, path_opt) in [
            ("agy.settings", cfg.agy.settings_file.as_ref()),
            ("agy_lead.settings", cfg.agy_lead.settings_file.as_ref()),
        ] {
            if let Some(path) = path_opt {
                rows.push(check_settings_file(label, path));
            }
        }
    }

    // 5. Toolchain probes
    for bin in ["git", "node", "npm", "cargo", "rustc", "flutter", "python3"] {
        let probe = probe_cli_version(bin);
        if probe.available {
            rows.push(DoctorRow {
                level: DoctorLevel::Ok,
                area: format!("tool:{bin}"),
                detail: probe.version.unwrap_or_else(|| "found".to_string()),
            });
        }
    }

    // 6. Stack auto-detection warnings
    let detected = detect_project_stack(&worktree);
    rows.push(DoctorRow {
        level: DoctorLevel::Ok,
        area: "stack".to_string(),
        detail: if detected.stacks.is_empty() {
            "generic repo".to_string()
        } else {
            format!(
                "{} ({} suggested checks)",
                detected.stacks.join(", "),
                detected.checks.len()
            )
        },
    });
    for w in detected.warnings {
        rows.push(DoctorRow {
            level: DoctorLevel::Warn,
            area: "stack warn".to_string(),
            detail: w,
        });
    }

    // 7. Skills registry health
    let (skills, skill_warns) = discover_skills(&worktree);
    rows.push(DoctorRow {
        level: if skill_warns.is_empty() {
            DoctorLevel::Ok
        } else {
            DoctorLevel::Warn
        },
        area: "skills".to_string(),
        detail: if skill_warns.is_empty() {
            format!("{} validated skill pack(s) ready", skills.len())
        } else {
            format!(
                "{} ready, {} warning(s): {}",
                skills.len(),
                skill_warns.len(),
                skill_warns[0]
            )
        },
    });

    // 8. Ledger & latest checkpoint integrity
    let ledger_path = state_dir.join("ledger.json");
    if ledger_path.exists() {
        let detail = fs::read_to_string(&ledger_path)
            .ok()
            .and_then(|s| serde_json::from_str::<MilestoneLedger>(&s).ok())
            .map(|l| format!("valid ({} completed milestone(s))", l.completed.len()));
        rows.push(match detail {
            Some(d) => DoctorRow {
                level: DoctorLevel::Ok,
                area: "ledger.json".to_string(),
                detail: d,
            },
            None => DoctorRow {
                level: DoctorLevel::Warn,
                area: "ledger.json".to_string(),
                detail: "unreadable or invalid JSON".to_string(),
            },
        });
    }
    if let Some(cp_path) = find_latest_checkpoint(&state_dir) {
        rows.push(match Checkpoint::load(&cp_path) {
            Ok(cp) => DoctorRow {
                level: DoctorLevel::Ok,
                area: "checkpoint".to_string(),
                detail: format!("latest {} ({})", cp.status, cp.phase),
            },
            Err(e) => DoctorRow {
                level: DoctorLevel::Warn,
                area: "checkpoint".to_string(),
                detail: e.message,
            },
        });
    }

    // 9. Optional live AGY quota probe
    if args.execute && agy_probe.available {
        let q = fetch_agy_quota(agy_bin, &worktree, Duration::from_secs(35));
        let detail = match (q.effective_remaining_percent(), q.reset_at, q.note) {
            (Some(rem), Some(reset), _) => format!("{rem:.0}% remaining (resets {reset})"),
            (Some(rem), None, _) => format!("{rem:.0}% remaining"),
            (None, _, Some(note)) => note,
            (None, _, None) => "no numeric quota reported".to_string(),
        };
        rows.push(DoctorRow {
            level: DoctorLevel::Ok,
            area: "agy usage".to_string(),
            detail,
        });
    }

    let fails = rows.iter().filter(|r| r.level == DoctorLevel::Fail).count();
    let warns = rows.iter().filter(|r| r.level == DoctorLevel::Warn).count();
    let (pill, tone) = if fails > 0 {
        ("ISSUES FOUND", Tone::Err)
    } else if warns > 0 {
        ("READY (WITH WARNINGS)", Tone::Warn)
    } else {
        ("HEALTHY", Tone::Ok)
    };

    ui.header(
        pill,
        tone,
        &[
            ("Repo", worktree.display().to_string()),
            ("Branch", branch),
            ("Engine", active_mode.as_str().to_string()),
            ("State", state_dir.display().to_string()),
        ],
    );

    println!();
    for r in &rows {
        let icon = match r.level {
            DoctorLevel::Ok => ui.agy("✓"),
            DoctorLevel::Warn => ui.amber("!"),
            DoctorLevel::Fail => ui.red("✕"),
        };
        println!("  {icon} {:<18} {}", ui.bold(&r.area), ui.muted(&r.detail));
    }
    println!(
        "\n  {} {} ok · {} warn · {} fail{}",
        ui.muted("Summary:"),
        rows.len() - warns - fails,
        warns,
        fails,
        if !args.execute {
            "  (pass --execute or `/doctor live` to probe `agy usage`)"
        } else {
            ""
        }
    );

    Ok(())
}

/// With `--fix`: moves an unparsable `preferences.toml` aside to `.bak` so qtr starts clean.
fn repair_corrupt_preferences(state_dir: &Path) -> Option<DoctorRow> {
    let path = state_dir.join("preferences.toml");
    let raw = fs::read_to_string(&path).ok()?;
    if toml::from_str::<crate::config::EnginePreferences>(&raw).is_ok() {
        return None;
    }
    let backup = state_dir.join("preferences.toml.bak");
    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    let moved = fs::rename(&path, &backup).is_ok();
    Some(DoctorRow {
        level: if moved {
            DoctorLevel::Ok
        } else {
            DoctorLevel::Fail
        },
        area: "fix: preferences".to_string(),
        detail: if moved {
            "preferences.toml was unreadable; backed up to preferences.toml.bak and reset"
                .to_string()
        } else {
            "preferences.toml is unreadable and could not be backed up".to_string()
        },
    })
}

fn check_settings_file(label: &str, path: &Path) -> DoctorRow {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return DoctorRow {
                level: DoctorLevel::Fail,
                area: label.to_string(),
                detail: format!("cannot read {}: {e}", path.display()),
            };
        }
    };
    let val: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return DoctorRow {
                level: DoctorLevel::Fail,
                area: label.to_string(),
                detail: format!("invalid JSON in {}: {e}", path.display()),
            };
        }
    };
    if let Some(allows) = val
        .get("permissions")
        .and_then(|p| p.get("allow"))
        .and_then(Value::as_array)
    {
        let risky = allows.iter().filter_map(Value::as_str).any(|s| {
            let l = s.to_ascii_lowercase();
            l.contains("bash(*)") || l.contains("command(*)") || l == "*"
        });
        if risky {
            return DoctorRow {
                level: DoctorLevel::Warn,
                area: label.to_string(),
                detail: format!("broad permission wildcard in {}", path.display()),
            };
        }
    }
    DoctorRow {
        level: DoctorLevel::Ok,
        area: label.to_string(),
        detail: format!("valid JSON ({})", path.display()),
    }
}
