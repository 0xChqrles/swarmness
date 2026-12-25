//! Error types for `hx-core`.

use std::path::PathBuf;
use thiserror::Error;

/// Unified result alias for `hx-core`.
pub type Result<T> = std::result::Result<T, HxCoreError>;

/// Errors produced by ledger, pack, and fixtures operations.
#[derive(Debug, Error)]
pub enum HxCoreError {
    #[error("I/O error at {path:?}: {source}")]
    IoPath {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sql(#[from] rusqlite::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("epistemic rule violation: {0}")]
    Epistemic(String),

    #[error("invalid event ({event_type}): {message}")]
    InvalidEvent { event_type: String, message: String },

    #[error("ledger corruption at line {line}: {message}")]
    Corruption { line: usize, message: String },

    #[error("blob integrity error for {hash}: {message}")]
    BlobIntegrity { hash: String, message: String },

    #[error("blob not found: {0}")]
    BlobNotFound(String),

    #[error("pack validation error: {0}")]
    PackValidation(String),

    #[error("fixture error in {path:?} line {line}: {message}")]
    Fixture {
        path: PathBuf,
        line: usize,
        message: String,
    },

    #[error("not found: {0}")]
    NotFound(String),
}

impl HxCoreError {
    pub(crate) fn io_path(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::IoPath {
            path: path.into(),
            source,
        }
    }
}
