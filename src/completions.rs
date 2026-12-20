use crate::error::{RunnerError, StopKind};

const SUBCOMMANDS: &[&str] = &[
    "shell",
    "init",
    "plan",
    "run",
    "status",
    "limits",
    "doctor",
    "report",
    "diff",
    "rollback",
    "update",
    "completions",
    "audit",
    "policy",
    "worktree",
    "pr",
];

const FLAGS: &[&str] = &[
    "--config",
    "--worktree",
    "--branch",
    "--state-dir",
    "--plan-file",
    "--out",
    "--goal",
    "--codex-bin",
    "--agy-bin",
    "--claude-bin",
    "--gemini-bin",
    "--codex-model",
    "--agy-model",
    "--engine",
    "--lead-provider",
    "--dev-provider",
    "--lead-model",
    "--lead-effort",
    "--dev-model",
    "--skill",
    "--ref",
    "--target-ref",
    "--max-plan-turns",
    "--max-milestones",
    "--milestone",
    "--commit-accepted",
    "--no-codex",
    "--execute",
    "--dry",
    "--dry-run",
    "--fix",
    "--resume",
    "--complex-review",
    "--agy-high",
    "--verify-agy-model",
    "--show-quota",
    "--parallel-checks",
    "--qa-gate",
    "--fail-fast",
    "--no-color",
    "--version",
    "--help",
];

const SHELLS: &[&str] = &["bash", "zsh", "fish", "powershell"];

fn words(items: &[&str]) -> String {
    items.join(" ")
}

/// Renders a shell completion script (static word lists; no network, no model calls).
pub fn render(shell: &str) -> Result<String, RunnerError> {
    let subs = words(SUBCOMMANDS);
    let flags = words(FLAGS);
    let shells = words(SHELLS);
    let script = match shell.to_ascii_lowercase().as_str() {
        "bash" => format!(
            "# qtr bash completion \u{2014} add to ~/.bashrc:  source <(qtr completions bash)\n\
_qtr() {{\n\
    local cur prev\n\
    cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
    prev=\"${{COMP_WORDS[COMP_CWORD-1]}}\"\n\
    if [ \"$COMP_CWORD\" -eq 1 ]; then\n\
        COMPREPLY=( $(compgen -W \"{subs} {flags}\" -- \"$cur\") )\n\
        return\n\
    fi\n\
    case \"$prev\" in\n\
        completions) COMPREPLY=( $(compgen -W \"{shells}\" -- \"$cur\") ); return ;;\n\
        --config|--plan-file|--out|--resume|--worktree|--state-dir) COMPREPLY=( $(compgen -f -- \"$cur\") ); return ;;\n\
        --engine) COMPREPLY=( $(compgen -W \"dual agy-solo no-codex\" -- \"$cur\") ); return ;;\n\
    esac\n\
    COMPREPLY=( $(compgen -W \"{flags}\" -- \"$cur\") )\n\
}}\n\
complete -F _qtr qtr\n"
        ),
        "zsh" => format!(
            "#compdef qtr\n\
# qtr zsh completion \u{2014} add to ~/.zshrc:  source <(qtr completions zsh)\n\
_qtr() {{\n\
    local -a subs flags shells\n\
    subs=({subs})\n\
    flags=({flags})\n\
    shells=({shells})\n\
    if (( CURRENT == 2 )); then\n\
        compadd -a subs flags\n\
    elif [[ ${{words[CURRENT-1]}} == completions ]]; then\n\
        compadd -a shells\n\
    elif [[ ${{words[CURRENT-1]}} == --engine ]]; then\n\
        compadd dual agy-solo no-codex\n\
    else\n\
        compadd -a flags\n\
    fi\n\
}}\n\
compdef _qtr qtr\n"
        ),
        "fish" => {
            let mut s = String::from(
                "# qtr fish completion \u{2014} save to ~/.config/fish/completions/qtr.fish\n",
            );
            for sub in SUBCOMMANDS {
                s.push_str(&format!(
                    "complete -c qtr -n '__fish_use_subcommand' -a {sub}\n"
                ));
            }
            s.push_str(&format!(
                "complete -c qtr -n '__fish_seen_subcommand_from completions' -a '{shells}'\n"
            ));
            for flag in FLAGS {
                s.push_str(&format!(
                    "complete -c qtr -l {}\n",
                    flag.trim_start_matches("--")
                ));
            }
            s
        }
        "powershell" | "pwsh" => format!(
            "# qtr PowerShell completion \u{2014} add to $PROFILE:  qtr completions powershell | Out-String | Invoke-Expression\n\
Register-ArgumentCompleter -Native -CommandName qtr -ScriptBlock {{\n\
    param($wordToComplete, $commandAst, $cursorPosition)\n\
    $items = '{subs} {flags}'.Split(' ')\n\
    $items | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{\n\
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n\
    }}\n\
}}\n"
        ),
        other => {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!("unknown shell '{other}' (use: {shells})"),
            ));
        }
    };
    Ok(script)
}

/// Entry point for `qtr completions <bash|zsh|fish|powershell>`.
pub fn run_completions(shell: Option<&str>) -> Result<(), RunnerError> {
    let shell = shell.ok_or_else(|| {
        RunnerError::new(
            StopKind::ConfigError,
            format!("usage: qtr completions <{}>", SHELLS.join("|")),
        )
    })?;
    print!("{}", render(shell)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_all_supported_shells_and_rejects_unknown() {
        for sh in SHELLS {
            let out = render(sh).unwrap();
            assert!(out.contains("qtr"), "{sh} script should mention qtr");
            assert!(
                out.contains("doctor"),
                "{sh} script should list subcommands"
            );
        }
        assert!(render("bash").unwrap().contains("complete -F _qtr qtr"));
        assert!(render("fish").unwrap().contains("-l fix"));
        assert!(render("tcsh").is_err());
    }

    #[test]
    fn completions_stay_in_sync_with_cli_flags() {
        let cli_src = include_str!("cli.rs");
        let mut start = 0;
        while let Some(pos) = cli_src[start..].find("\"--") {
            let abs = start + pos + 1;
            if let Some(end) = cli_src[abs..].find('"') {
                let token = &cli_src[abs..abs + end];
                if token.len() > 2
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && !token.ends_with('-')
                {
                    assert!(
                        FLAGS.contains(&token),
                        "flag {token} in cli.rs missing from completions.rs FLAGS"
                    );
                }
                start = abs + end + 1;
            } else {
                break;
            }
        }
    }
}
