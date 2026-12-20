use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopKind {
    ConfigError,
    PreflightFailed,
    LockHeld,
    InvalidModelOutput,
    OutOfScopeChange,
    CheckFailed,
    PermissionDenied,
    ModelFailed,
    Timeout,
    Interrupted,
    BudgetExhausted,
    BlockedByCodex,
    StoppedForReview,
    QuotaLow,
    IoError,
}

impl StopKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ConfigError => "config_error",
            Self::PreflightFailed => "preflight_failed",
            Self::LockHeld => "lock_held",
            Self::InvalidModelOutput => "invalid_model_output",
            Self::OutOfScopeChange => "out_of_scope_change",
            Self::CheckFailed => "check_failed",
            Self::PermissionDenied => "permission_denied",
            Self::ModelFailed => "model_failed",
            Self::Timeout => "timed_out",
            Self::Interrupted => "interrupted",
            Self::BudgetExhausted => "budget_exhausted",
            Self::BlockedByCodex => "blocked_by_codex",
            Self::StoppedForReview => "stopped_for_review",
            Self::QuotaLow => "quota_low",
            Self::IoError => "io_error",
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::ConfigError => 2,
            Self::PreflightFailed => 3,
            Self::LockHeld => 4,
            Self::InvalidModelOutput => 5,
            Self::OutOfScopeChange => 6,
            Self::CheckFailed => 7,
            Self::PermissionDenied => 8,
            Self::ModelFailed => 9,
            Self::Timeout => 124,
            Self::Interrupted => 130,
            Self::BudgetExhausted => 10,
            Self::BlockedByCodex => 11,
            Self::StoppedForReview => 12,
            Self::QuotaLow => 13,
            Self::IoError => 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunnerError {
    pub kind: StopKind,
    pub message: String,
}

impl RunnerError {
    pub fn new(kind: StopKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for RunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for RunnerError {}
