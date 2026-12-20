use std::path::PathBuf;

use crate::error::{RunnerError, StopKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Shell,
    Run,
    Init,
    Plan,
    Status,
    Limits,
    Doctor,
    Report,
    Diff,
    Rollback,
    Update,
    Completions,
    Audit,
    Policy,
    Worktree,
    Pr,
    Pkg,
}

#[derive(Debug, Clone)]
pub struct CliArgs {
    pub command: Command,
    pub config: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub plan_file: Option<PathBuf>,
    pub out_file: Option<PathBuf>,
    pub goal: Option<String>,
    pub codex_bin: Option<String>,
    pub agy_bin: Option<String>,
    pub claude_bin: Option<String>,
    pub gemini_bin: Option<String>,
    pub codex_model: Option<String>,
    pub agy_model: Option<String>,
    pub engine: Option<String>,
    pub lead_provider: Option<String>,
    pub dev_provider: Option<String>,
    pub lead_model: Option<String>,
    pub lead_effort: Option<String>,
    pub dev_model: Option<String>,
    pub skill: Option<String>,
    pub target_ref: Option<String>,
    pub max_plan_turns: u32,
    pub max_milestones: Option<u32>,
    pub milestone: Option<String>,
    pub commit_accepted: bool,
    pub no_codex: bool,
    pub execute: bool,
    pub dry_run: bool,
    pub resume: Option<PathBuf>,
    pub complex_review: bool,
    pub agy_high: bool,
    pub verify_agy_model: bool,
    pub show_quota: bool,
    pub parallel_checks: bool,
    pub qa_gate: bool,
    pub fail_fast: bool,
    pub no_color: bool,
    pub fix: bool,
    pub completion_shell: Option<String>,
    pub sub_args: Vec<String>,
    pub version: bool,
    pub help: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            command: Command::Run,
            config: None,
            worktree: None,
            branch: None,
            state_dir: None,
            plan_file: None,
            out_file: None,
            goal: None,
            codex_bin: None,
            agy_bin: None,
            claude_bin: None,
            gemini_bin: None,
            codex_model: None,
            agy_model: None,
            engine: None,
            lead_provider: None,
            dev_provider: None,
            lead_model: None,
            lead_effort: None,
            dev_model: None,
            skill: None,
            target_ref: None,
            max_plan_turns: 6,
            max_milestones: None,
            milestone: None,
            commit_accepted: false,
            no_codex: false,
            execute: false,
            dry_run: false,
            resume: None,
            complex_review: false,
            agy_high: false,
            verify_agy_model: false,
            show_quota: false,
            parallel_checks: false,
            qa_gate: false,
            fail_fast: false,
            no_color: false,
            fix: false,
            completion_shell: None,
            sub_args: Vec::new(),
            version: false,
            help: false,
        }
    }
}

impl CliArgs {
    pub fn parse<I>(iter: I) -> Result<Self, RunnerError>
    where
        I: IntoIterator<Item = String>,
    {
        let mut out = Self::default();
        let mut raw_args: Vec<String> = iter.into_iter().collect();

        let mut explicit_subcommand = false;
        if let Some(first) = raw_args.first().map(String::as_str) {
            match first {
                "shell" => {
                    out.command = Command::Shell;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "init" => {
                    out.command = Command::Init;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "plan" => {
                    out.command = Command::Plan;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "run" => {
                    out.command = Command::Run;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "status" => {
                    out.command = Command::Status;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "limits" => {
                    out.command = Command::Limits;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "doctor" => {
                    out.command = Command::Doctor;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "report" => {
                    out.command = Command::Report;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "diff" => {
                    out.command = Command::Diff;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "rollback" => {
                    out.command = Command::Rollback;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "update" => {
                    out.command = Command::Update;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                }
                "completions" => {
                    out.command = Command::Completions;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                    if raw_args.first().is_some_and(|a| !a.starts_with('-')) {
                        out.completion_shell = Some(raw_args.remove(0));
                    }
                }
                "pkg" => {
                    out.command = Command::Pkg;
                    raw_args.remove(0);
                    explicit_subcommand = true;
                    for a in raw_args.drain(..) {
                        if a == "--execute" {
                            out.execute = true;
                        } else if a == "--help" || a == "-h" {
                            out.help = true;
                        } else {
                            out.sub_args.push(a);
                        }
                    }
                }
                "audit" | "policy" | "worktree" | "pr" => {
                    out.command = match first {
                        "audit" => Command::Audit,
                        "policy" => Command::Policy,
                        "worktree" => Command::Worktree,
                        _ => Command::Pr,
                    };
                    raw_args.remove(0);
                    explicit_subcommand = true;
                    while raw_args.first().is_some_and(|a| !a.starts_with('-')) {
                        out.sub_args.push(raw_args.remove(0));
                    }
                }
                _ => {}
            }
        }

        let mut args = raw_args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => out.help = true,
                "-V" | "--version" => out.version = true,
                "--config" => out.config = Some(PathBuf::from(next_value(&mut args, "--config")?)),
                "--worktree" => {
                    out.worktree = Some(PathBuf::from(next_value(&mut args, "--worktree")?));
                }
                "--branch" => out.branch = Some(next_value(&mut args, "--branch")?),
                "--state-dir" => {
                    out.state_dir = Some(PathBuf::from(next_value(&mut args, "--state-dir")?));
                }
                "--plan-file" => {
                    out.plan_file = Some(PathBuf::from(next_value(&mut args, "--plan-file")?));
                }
                "--out" => out.out_file = Some(PathBuf::from(next_value(&mut args, "--out")?)),
                "--goal" => out.goal = Some(next_value(&mut args, "--goal")?),
                "--codex-bin" => out.codex_bin = Some(next_value(&mut args, "--codex-bin")?),
                "--agy-bin" => out.agy_bin = Some(next_value(&mut args, "--agy-bin")?),
                "--claude-bin" => out.claude_bin = Some(next_value(&mut args, "--claude-bin")?),
                "--gemini-bin" => out.gemini_bin = Some(next_value(&mut args, "--gemini-bin")?),
                "--codex-model" => out.codex_model = Some(next_value(&mut args, "--codex-model")?),
                "--agy-model" => out.agy_model = Some(next_value(&mut args, "--agy-model")?),
                "--engine" => out.engine = Some(next_value(&mut args, "--engine")?),
                "--lead-provider" => {
                    out.lead_provider = Some(next_value(&mut args, "--lead-provider")?);
                }
                "--dev-provider" => {
                    out.dev_provider = Some(next_value(&mut args, "--dev-provider")?);
                }
                "--lead-model" => out.lead_model = Some(next_value(&mut args, "--lead-model")?),
                "--lead-effort" => out.lead_effort = Some(next_value(&mut args, "--lead-effort")?),
                "--dev-model" => out.dev_model = Some(next_value(&mut args, "--dev-model")?),
                "--skill" => out.skill = Some(next_value(&mut args, "--skill")?),
                "--ref" | "--target-ref" => {
                    out.target_ref = Some(next_value(&mut args, "--ref")?);
                }
                "--max-plan-turns" => {
                    let v = next_value(&mut args, "--max-plan-turns")?;
                    let parsed: u32 = v.parse().map_err(|_| {
                        RunnerError::new(
                            StopKind::ConfigError,
                            format!("invalid --max-plan-turns value '{v}'"),
                        )
                    })?;
                    if parsed == 0 {
                        return Err(RunnerError::new(
                            StopKind::ConfigError,
                            "--max-plan-turns must be >= 1",
                        ));
                    }
                    out.max_plan_turns = parsed;
                }
                "--max-milestones" => {
                    let v = next_value(&mut args, "--max-milestones")?;
                    let parsed: u32 = v.parse().map_err(|_| {
                        RunnerError::new(
                            StopKind::ConfigError,
                            format!("invalid --max-milestones value '{v}'"),
                        )
                    })?;
                    if parsed == 0 {
                        return Err(RunnerError::new(
                            StopKind::ConfigError,
                            "--max-milestones must be >= 1",
                        ));
                    }
                    out.max_milestones = Some(parsed);
                }
                "--resume" => out.resume = Some(PathBuf::from(next_value(&mut args, "--resume")?)),
                "--milestone" => out.milestone = Some(next_value(&mut args, "--milestone")?),
                "--commit-accepted" => out.commit_accepted = true,
                "--no-codex" => out.no_codex = true,
                "--execute" => {
                    out.execute = true;
                    out.dry_run = false;
                }
                "--dry-run" | "--dry" => {
                    out.dry_run = true;
                    out.execute = false;
                }
                "--complex-review" => out.complex_review = true,
                "--agy-high" => out.agy_high = true,
                "--verify-agy-model" => out.verify_agy_model = true,
                "--show-quota" => out.show_quota = true,
                "--parallel-checks" => out.parallel_checks = true,
                "--qa-gate" => out.qa_gate = true,
                "--fail-fast" => out.fail_fast = true,
                "--no-color" => out.no_color = true,
                "--fix" => out.fix = true,
                other => {
                    return Err(RunnerError::new(
                        StopKind::ConfigError,
                        format!("unknown argument: {other} (run with --help for usage)"),
                    ));
                }
            }
        }

        if out.help || out.version {
            return Ok(out);
        }

        // Bare `qtr` (no subcommand and no explicit config/plan/resume) opens the interactive shell!
        if !explicit_subcommand
            && out.config.is_none()
            && out.plan_file.is_none()
            && out.resume.is_none()
            && !out.no_codex
        {
            out.command = Command::Shell;
        }

        if out.command == Command::Run
            && out.no_codex
            && out.plan_file.is_none()
            && out.resume.is_none()
            && out.milestone.is_none()
            && out.max_milestones.unwrap_or(1) == 1
        {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                "--no-codex requires --plan-file <path> (or --resume <checkpoint>)",
            ));
        }

        Ok(out)
    }

    pub fn usage() -> &'static str {
        concat!(
            "QTR v",
            env!("CARGO_PKG_VERSION"),
            " · Built by QT LabX (qtlabx-relay)\n\
Multi-Engine AI Coordinator — Dual (Codex + AGY) & AGY-Solo

USAGE:
  qtr                                     (interactive chat, engine selector, skills & slash commands)
  qtr init     [--worktree DIR] [--branch NAME] [--engine MODE] [--out FILE]
  qtr plan     [--worktree DIR] [--branch NAME] [--engine MODE] [--goal TEXT] [--out FILE] [--execute]
  qtr run      [--config FILE] [--worktree DIR] [--branch NAME] [--engine MODE] [--max-milestones N] [--execute]
  qtr status   [--worktree DIR] [--state-dir DIR]
  qtr limits   [--config FILE] [--worktree DIR] [--state-dir DIR] [--execute]
  qtr doctor   [--config FILE] [--worktree DIR] [--state-dir DIR] [--engine MODE] [--execute] [--fix]
  qtr report   [--config FILE] [--worktree DIR] [--state-dir DIR] [--out FILE]
  qtr diff     [--worktree DIR] [--ref GIT_REF]
  qtr rollback [--worktree DIR] [--ref GIT_REF] [--execute]
  qtr update                              (check latest GitHub Release & show update commands)
  qtr completions <bash|zsh|fish|powershell>   (print a shell completion script)
  qtr audit    [verify|tail] [--worktree DIR] [--state-dir DIR]
  qtr policy   [check|init] [--worktree DIR]
  qtr worktree [list|create <id>|remove <id>] [--worktree DIR] [--execute]
  qtr pr       [--worktree DIR] [--state-dir DIR] [--execute]
  qtr --config <FILE> [OPTIONS]   (backward-compatible alias for `run`)

DEFAULT BEHAVIOR:
  Interactive `qtr` starts LIVE by default (no --execute needed; pass --dry-run or type /dry
  to stay offline). Headless subcommands (`run`, `plan`, `rollback`, `limits`, `doctor`) remain
  safe dry-run by default until you pass --execute.

COMMON OPTIONS:
  --worktree <DIR>       Target Git repo/worktree (defaults to current folder's Git root)
  --branch <NAME>        Expected Git branch (auto-detected for init/plan/cwd run)
  --state-dir <DIR>      External state dir (defaults to ~/.local/state/qtr/<repo>)
  --config <FILE>        Path to approved TOML roadmap/config
  --out <FILE>           Output path for init/plan/report
  --goal <TEXT>          Initial project goal for `plan` (also prompts interactively)
  --engine <MODE>        Engine mode: dual | agy-solo | no-codex
  --lead-provider <CLI>  Lead CLI provider: codex | agy | claude | gemini
  --dev-provider <CLI>   Dev CLI provider: agy | claude | gemini
  --lead-model <MODEL>   Override Lead model (Codex in dual, AGY Lead in agy-solo)
  --lead-effort <EFFORT> Override Lead effort (none|low|medium|high|xhigh|max)
  --dev-model <MODEL>    Override Developer AGY model
  --skill <NAME>         Attach a validated skill pack (e.g. security-audit, tdd-feature)
  --ref <GIT_REF>        Target Git ref for `diff` / `rollback`
  --codex-bin <BIN>      Override Codex executable (default: codex)
  --agy-bin <BIN>        Override AGY executable (default: agy)
  --codex-model <MODEL>  Override Codex model
  --agy-model <MODEL>    Override AGY model
  --max-plan-turns <N>   Max interactive turns in `plan` (default: 6)
  --max-milestones <N>   Max approved milestones to execute in one `run` (default: config value)
  --milestone <ID>       Run one specific owner-approved milestone ID (skips Lead plan call)
  --commit-accepted      Opt-in: create one local Git commit after checks pass & Lead ACCEPTS
  --plan-file <FILE>     Consume a saved single-milestone plan JSON
  --no-codex             Zero Lead calls (alias for --engine no-codex; stops at review)
  --execute              Actually execute sibling CLI processes, checks, or rollback
  --dry-run              Start interactive `qtr` in offline dry-run mode (no model calls)
  --resume <FILE>        Explicitly resume from a checkpoint JSON file
  --complex-review       Explicitly opt in to Codex complex_review_model
  --agy-high             Explicitly opt in to AGY high_effort
  --verify-agy-model     Verify AGY model appears in `agy models` before calling AGY
  --show-quota           Query `agy usage --output-format json` during `--execute`
  --parallel-checks      Run independent read-only check groups concurrently
  --qa-gate              Run one fresh read-only AGY QA diff review before Lead review
  --fail-fast            Stop remaining checks on first failure during inner test loop
  --fix                  With `doctor`: reclaim confirmed-stale locks & repair unreadable prefs
  --no-color             Disable ANSI terminal colors
  -V, --version          Print version and exit
  -h, --help             Print this help text
"
        )
    }
}

fn next_value<I: Iterator<Item = String>>(iter: &mut I, flag: &str) -> Result<String, RunnerError> {
    iter.next().ok_or_else(|| {
        RunnerError::new(
            StopKind::ConfigError,
            format!("missing value for flag {flag}"),
        )
    })
}
