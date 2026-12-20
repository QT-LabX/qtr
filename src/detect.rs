use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::config::CheckCommand;

#[derive(Debug, Clone)]
pub struct DetectedStack {
    pub stacks: Vec<String>,
    pub checks: Vec<CheckCommand>,
    pub warnings: Vec<String>,
}

/// Inspects repository manifests (zero model calls) to suggest accurate `CheckCommand`
/// entries with exact `cwd`, `parallel_group`, and `read_only` metadata.
pub fn detect_project_stack(worktree: &Path) -> DetectedStack {
    let mut stacks = Vec::new();
    let mut checks = Vec::new();
    let mut warnings = Vec::new();

    // Always include fast git whitespace sanity check.
    checks.push(CheckCommand {
        name: "Diff whitespace".to_string(),
        program: "git".to_string(),
        args: vec!["diff".to_string(), "--check".to_string()],
        cwd: None,
        parallel_group: Some("fast".to_string()),
        read_only: true,
    });

    // Rust (root Cargo.toml)
    if worktree.join("Cargo.toml").is_file() {
        stacks.push("rust".to_string());
        checks.push(CheckCommand {
            name: "Cargo fmt".to_string(),
            program: "cargo".to_string(),
            args: vec!["fmt".to_string(), "--check".to_string()],
            cwd: None,
            parallel_group: Some("fast".to_string()),
            read_only: true,
        });
        checks.push(CheckCommand {
            name: "Cargo clippy".to_string(),
            program: "cargo".to_string(),
            args: vec![
                "clippy".to_string(),
                "--all-targets".to_string(),
                "--".to_string(),
                "-D".to_string(),
                "warnings".to_string(),
            ],
            cwd: None,
            parallel_group: None,
            read_only: true,
        });
        checks.push(CheckCommand {
            name: "Cargo test".to_string(),
            program: "cargo".to_string(),
            args: vec!["test".to_string()],
            cwd: None,
            parallel_group: None,
            read_only: false,
        });
    }

    // Node / npm / workspaces
    let root_pkg = worktree.join("package.json");
    if root_pkg.is_file() {
        stacks.push("node".to_string());
        if !worktree.join("node_modules").is_dir() {
            warnings.push(
                "node_modules/ is missing at repo root — run `npm ci` or `npm install` before live checks".to_string(),
            );
        }
        if let Ok(raw) = fs::read_to_string(&root_pkg)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
        {
            let has_workspaces = val.get("workspaces").is_some();
            if has_workspaces {
                detect_npm_workspaces(worktree, &mut checks);
            } else if val
                .get("scripts")
                .and_then(|s| s.get("test"))
                .and_then(Value::as_str)
                .is_some()
            {
                checks.push(CheckCommand {
                    name: "Node tests".to_string(),
                    program: "npm".to_string(),
                    args: vec!["test".to_string()],
                    cwd: None,
                    parallel_group: None,
                    read_only: false,
                });
            }
        }
        if worktree.join("tsconfig.json").is_file() {
            checks.push(CheckCommand {
                name: "TypeScript check".to_string(),
                program: "npx".to_string(),
                args: vec![
                    "--no-install".to_string(),
                    "tsc".to_string(),
                    "--noEmit".to_string(),
                    "--incremental".to_string(),
                    "false".to_string(),
                ],
                cwd: None,
                parallel_group: Some("types".to_string()),
                read_only: true,
            });
        }
    }

    // Flutter / Dart (root or apps/*/pubspec.yaml)
    let mut flutter_dirs = Vec::new();
    if worktree.join("pubspec.yaml").is_file() {
        flutter_dirs.push(None);
    }
    for parent in ["apps", "packages"] {
        let dir = worktree.join(parent);
        if dir.is_dir()
            && let Ok(entries) = fs::read_dir(&dir)
        {
            let mut subdirs: Vec<_> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.join("pubspec.yaml").is_file())
                .collect();
            subdirs.sort();
            for sub in subdirs {
                if let Ok(rel) = sub.strip_prefix(worktree) {
                    flutter_dirs.push(Some(rel.to_string_lossy().replace('\\', "/")));
                }
            }
        }
    }
    if !flutter_dirs.is_empty() {
        stacks.push("flutter".to_string());
        for rel_opt in flutter_dirs {
            let abs = match rel_opt {
                Some(ref r) => worktree.join(r),
                None => worktree.to_path_buf(),
            };
            let label = rel_opt
                .as_deref()
                .map(|r| format!("Flutter tests ({r})"))
                .unwrap_or_else(|| "Flutter tests".to_string());
            if !abs.join(".dart_tool").join("package_config.json").is_file() {
                warnings.push(format!(
                    "{} is missing .dart_tool/package_config.json — run `flutter pub get` there before `flutter test --no-pub`",
                    rel_opt.as_deref().unwrap_or(".")
                ));
            }
            checks.push(CheckCommand {
                name: label,
                program: "flutter".to_string(),
                args: vec!["test".to_string(), "--no-pub".to_string()],
                cwd: rel_opt,
                parallel_group: None,
                read_only: false,
            });
        }
    }

    // Python
    if worktree.join("pyproject.toml").is_file() || worktree.join("pytest.ini").is_file() {
        stacks.push("python".to_string());
        checks.push(CheckCommand {
            name: "Python pytest".to_string(),
            program: "pytest".to_string(),
            args: Vec::new(),
            cwd: None,
            parallel_group: None,
            read_only: false,
        });
    }

    DetectedStack {
        stacks,
        checks,
        warnings,
    }
}

fn detect_npm_workspaces(worktree: &Path, checks: &mut Vec<CheckCommand>) {
    let apps_dir = worktree.join("apps");
    if !apps_dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(&apps_dir) else {
        return;
    };
    let mut subdirs: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("package.json").is_file())
        .collect();
    subdirs.sort();

    for sub in subdirs {
        let Ok(rel) = sub.strip_prefix(worktree) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if let Ok(raw) = fs::read_to_string(sub.join("package.json"))
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val
                .get("scripts")
                .and_then(|s| s.get("test"))
                .and_then(Value::as_str)
                .is_some()
        {
            let ws_name = val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&rel_str)
                .to_string();
            checks.push(CheckCommand {
                name: format!("Tests ({ws_name})"),
                program: "npm".to_string(),
                args: vec![
                    "test".to_string(),
                    "--workspace".to_string(),
                    rel_str.clone(),
                ],
                cwd: None,
                parallel_group: None,
                read_only: false,
            });
        }
        let tsconfig = sub.join("tsconfig.json");
        if tsconfig.is_file() {
            checks.push(CheckCommand {
                name: format!("Types ({rel_str})"),
                program: "npx".to_string(),
                args: vec![
                    "--no-install".to_string(),
                    "tsc".to_string(),
                    "--noEmit".to_string(),
                    "--incremental".to_string(),
                    "false".to_string(),
                    "-p".to_string(),
                    format!("{rel_str}/tsconfig.json"),
                ],
                cwd: None,
                parallel_group: Some("types".to_string()),
                read_only: true,
            });
        }
    }
}

pub fn format_detected_checks_for_prompt(detected: &DetectedStack) -> String {
    if detected.checks.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = detected
        .checks
        .iter()
        .map(|c| {
            let cwd_note = c
                .cwd
                .as_deref()
                .map(|d| format!(" (cwd={d})"))
                .unwrap_or_default();
            format!("- {}: {} {}{cwd_note}", c.name, c.program, c.args.join(" "))
        })
        .collect();
    format!(
        "Auto-detected repo stacks: {}\nSuggested safe check commands:\n{}\n",
        if detected.stacks.is_empty() {
            "generic".to_string()
        } else {
            detected.stacks.join(", ")
        },
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_multi_stack_with_exact_flutter_cwd() {
        let root = std::env::temp_dir().join(format!(
            "qtr-detect-{}-{}",
            std::process::id(),
            crate::state::make_run_id()
        ));
        fs::create_dir_all(root.join("apps/mobile")).unwrap();
        fs::create_dir_all(root.join("apps/api")).unwrap();
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"workspaces":["apps/*"],"scripts":{"test":"echo ok"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("apps/api/package.json"),
            r#"{"name":"@demo/api","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        fs::write(root.join("apps/api/tsconfig.json"), "{}").unwrap();
        fs::write(root.join("apps/mobile/pubspec.yaml"), "name: mobile\n").unwrap();

        let detected = detect_project_stack(&root);
        assert!(detected.stacks.contains(&"rust".to_string()));
        assert!(detected.stacks.contains(&"node".to_string()));
        assert!(detected.stacks.contains(&"flutter".to_string()));

        let flutter = detected
            .checks
            .iter()
            .find(|c| c.program == "flutter")
            .expect("flutter check");
        assert_eq!(flutter.cwd.as_deref(), Some("apps/mobile"));
        assert!(detected.warnings.iter().any(|w| w.contains(".dart_tool")));
        assert!(detected.warnings.iter().any(|w| w.contains("node_modules")));

        let _ = fs::remove_dir_all(&root);
    }
}
