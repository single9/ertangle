//! Agent authentication status types shared across daemon, adapter, and UI.

use serde::{Deserialize, Serialize};

/// Health state of an agent's local authentication credentials.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    /// Credentials are present and not expired.
    Ready,
    /// Credentials are valid but nearing expiration (e.g., within 30 minutes).
    Expiring,
    /// Credentials are present but expired.
    Expired,
    /// No credentials or API keys found on a platform where they are expected.
    Missing,
    /// Cannot determine authentication state locally (e.g., macOS Keychain or custom provider).
    #[default]
    Unknown,
}

impl AuthState {
    /// Returns the stable lowercase snake_case identifier for this state.
    pub fn id(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Expiring => "expiring",
            Self::Expired => "expired",
            Self::Missing => "missing",
            Self::Unknown => "unknown",
        }
    }

    /// Returns `true` if an agent in this auth state may be scheduled for work.
    ///
    /// `Unknown` is treated as schedulable to avoid false-blocking agents whose
    /// credentials live in an inaccessible store (such as macOS Keychain).
    pub fn is_schedulable(self) -> bool {
        matches!(self, Self::Ready | Self::Expiring | Self::Unknown)
    }
}

/// Snapshot of an agent's probed authentication status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    /// Agent identifier (e.g., `"claude"`, `"codex"`).
    pub agent: String,
    /// Probed authentication state.
    pub state: AuthState,
    /// Optional human-readable explanation (e.g., source env var or expiry reason).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Unix epoch milliseconds when this probe ran.
    #[serde(default)]
    pub checked_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_state_schedulable_and_ids() {
        assert!(AuthState::Ready.is_schedulable());
        assert!(AuthState::Expiring.is_schedulable());
        assert!(AuthState::Unknown.is_schedulable());
        assert!(!AuthState::Expired.is_schedulable());
        assert!(!AuthState::Missing.is_schedulable());

        assert_eq!(AuthState::Ready.id(), "ready");
        assert_eq!(AuthState::Expiring.id(), "expiring");
        assert_eq!(AuthState::Expired.id(), "expired");
        assert_eq!(AuthState::Missing.id(), "missing");
        assert_eq!(AuthState::Unknown.id(), "unknown");
        assert_eq!(AuthState::default(), AuthState::Unknown);
    }

    #[test]
    fn auth_status_serde_roundtrip() {
        let status = AuthStatus {
            agent: "claude".to_string(),
            state: AuthState::Expiring,
            detail: Some("expires in 10m".to_string()),
            checked_ms: 1_700_000_000_000,
        };
        let json = serde_json::to_string(&status).expect("AuthStatus should serialize");
        let parsed: AuthStatus =
            serde_json::from_str(&json).expect("AuthStatus should deserialize");
        assert_eq!(parsed, status);
    }
}
