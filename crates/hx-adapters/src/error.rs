//! Error types for `hx-adapters`.

use thiserror::Error;

use crate::types::PreflightRefusalReason;

pub type Result<T> = std::result::Result<T, AdapterError>;

#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("core error: {0}")]
    Core(#[from] hx_core::HxCoreError),

    #[error("preflight refused for {tool}: {reason}{}", detail.as_deref().map(|d| format!(" ({d})")).unwrap_or_default())]
    PreflightRefused {
        tool: String,
        reason: PreflightRefusalReason,
        detail: Option<String>,
    },

    #[error("failed to spawn tool process: {0}")]
    SpawnFailed(String),

    #[error("failed to resume session: {0}")]
    ResumeFailed(String),

    #[error("invalid stub scenario: {0}")]
    InvalidScenario(String),

    #[error("invalid adapter configuration: {0}")]
    InvalidConfig(String),

    #[error("quota probe failed: {0}")]
    ProbeFailed(String),

    #[error("invalid quota data: {0}")]
    InvalidQuota(String),

    /// A whole sentence for the owner, shown as it is.
    #[error("{0}")]
    Plain(String),
}
