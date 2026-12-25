//! Error types for `hx-release`.

use thiserror::Error;

/// Unified result alias for `hx-release`.
pub type Result<T> = std::result::Result<T, ReleaseError>;

/// Errors produced by the export filter, calibration panel LOO, release rule,
/// approval engine, mock official server, and release controller.
#[derive(Debug, Error)]
pub enum ReleaseError {
    #[error("core error: {0}")]
    Core(#[from] hx_core::HxCoreError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sql(#[from] rusqlite::Error),

    #[error("calibration error: {0}")]
    Calibration(#[from] hx_judge::CalibrationError),

    #[error("chance refusal: {0}")]
    ChanceRefusal(#[from] hx_judge::ChanceRefusal),

    #[error("export refused at step '{step}' ({reason}): {detail}")]
    ExportRefused {
        step: String,
        reason: String,
        detail: String,
    },

    #[error("approval refused ({reason}): {detail}")]
    ApprovalRefused { reason: String, detail: String },

    #[error("release guard failed ({guard}): {reason}")]
    GuardFailed { guard: String, reason: String },

    #[error("invalid release transition {from} -> {to}: {detail}")]
    InvalidTransition {
        from: String,
        to: String,
        detail: String,
    },

    #[error("mock official server error: {0}")]
    MockServer(String),

    #[error("panel error: {0}")]
    Panel(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),
}
