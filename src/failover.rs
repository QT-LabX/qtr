//! Provider fail-over classification and deterministic fallback selection (F-08).
//!
//! When a provider hits quota exhaustion, rate limits, or missing CLI errors,
//! `qtr` can deterministically select the next installed sandboxed provider
//! without ever weakening sandbox flags or silently bypassing failures.

use crate::config::{DevProvider, LeadProvider};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailoverReason {
    QuotaExhausted,
    RateLimited,
    CliUnavailable,
    AuthExpired,
}

impl FailoverReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuotaExhausted => "quota_exhausted",
            Self::RateLimited => "rate_limited",
            Self::CliUnavailable => "cli_unavailable",
            Self::AuthExpired => "auth_expired",
        }
    }
}

/// Classifies whether a provider failure qualifies for automatic fail-over.
/// Permission/sandbox denials and schema errors deliberately do NOT fail over.
pub fn classify_failover(stdout: &str, stderr: &str) -> Option<FailoverReason> {
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if combined.contains("quota exceeded")
        || combined.contains("insufficient quota")
        || combined.contains("usage limit")
        || combined.contains("out of credits")
    {
        return Some(FailoverReason::QuotaExhausted);
    }
    if combined.contains("rate limit")
        || combined.contains("too many requests")
        || combined.contains("http 429")
        || combined.contains("status 429")
        || combined.contains("status: 429")
        || combined.contains("code 429")
        || combined.contains("error 429")
        || combined.contains("429 too many")
    {
        return Some(FailoverReason::RateLimited);
    }
    if combined.contains("not logged in")
        || combined.contains("authentication required")
        || combined.contains("token expired")
        || combined.contains("invalid api key")
    {
        return Some(FailoverReason::AuthExpired);
    }
    if combined.contains("no such file or directory")
        || combined.contains("command not found")
        || combined.contains("failed to spawn")
    {
        return Some(FailoverReason::CliUnavailable);
    }
    None
}

/// Picks the next installed Lead provider excluding `current` and any `tried` providers.
#[allow(dead_code)]
pub fn next_lead_fallback(
    current: LeadProvider,
    installed: &[LeadProvider],
    tried: &[LeadProvider],
) -> Option<LeadProvider> {
    const ORDER: [LeadProvider; 4] = [
        LeadProvider::Codex,
        LeadProvider::Agy,
        LeadProvider::Claude,
        LeadProvider::Gemini,
    ];
    ORDER
        .into_iter()
        .find(|cand| *cand != current && !tried.contains(cand) && installed.contains(cand))
}

/// Picks the next installed Dev provider excluding `current` and any `tried` providers.
#[allow(dead_code)]
pub fn next_dev_fallback(
    current: DevProvider,
    installed: &[DevProvider],
    tried: &[DevProvider],
) -> Option<DevProvider> {
    const ORDER: [DevProvider; 3] = [DevProvider::Agy, DevProvider::Claude, DevProvider::Gemini];
    ORDER
        .into_iter()
        .find(|cand| *cand != current && !tried.contains(cand) && installed.contains(cand))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_quota_and_rate_limits_but_not_sandbox_denials() {
        assert_eq!(
            classify_failover("", "Error: quota exceeded for this billing period"),
            Some(FailoverReason::QuotaExhausted)
        );
        assert_eq!(
            classify_failover("HTTP 429 too many requests", ""),
            Some(FailoverReason::RateLimited)
        );
        assert_eq!(
            classify_failover("", "authentication required — please sign in"),
            Some(FailoverReason::AuthExpired)
        );
        assert_eq!(classify_failover("", "permission denied by sandbox"), None);
        assert_eq!(
            classify_failover("429 tests passed in 1.2s (sha a429bc)", ""),
            None
        );
    }

    #[test]
    fn selects_next_installed_untried_provider() {
        let installed = [LeadProvider::Codex, LeadProvider::Agy, LeadProvider::Claude];
        assert_eq!(
            next_lead_fallback(LeadProvider::Codex, &installed, &[]),
            Some(LeadProvider::Agy)
        );
        assert_eq!(
            next_lead_fallback(LeadProvider::Codex, &installed, &[LeadProvider::Agy]),
            Some(LeadProvider::Claude)
        );
        assert_eq!(
            next_lead_fallback(
                LeadProvider::Codex,
                &installed,
                &[LeadProvider::Agy, LeadProvider::Claude]
            ),
            None
        );
        assert_eq!(
            next_dev_fallback(
                DevProvider::Agy,
                &[DevProvider::Agy, DevProvider::Gemini],
                &[]
            ),
            Some(DevProvider::Gemini)
        );
    }
}
