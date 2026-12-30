//! What every part here needs: its error, and files that are written whole or read with a limit.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
pub use hx_adapters::remove_tree_force;
use serde::Serialize;
use thiserror::Error;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum BenchError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("ledger error: {0}")]
    Core(#[from] hx_core::HxCoreError),

    #[error("git error: {0}")]
    Git(String),

    #[error("adapter error: {0}")]
    Adapter(#[from] hx_adapters::AdapterError),

    #[error("another engine has this goal")]
    SupervisorAlreadyRunning,

    #[error("refused: {0}")]
    Refused(String),

    #[error("{0}")]
    SupervisorSilent(String),

    /// The request was taken up and never answered: it may have been carried out.
    #[error("{0}")]
    ResultUnknown(String),
}

/// The words of an error without what they are called inside hx.
pub fn plain(e: BenchError) -> String {
    match e {
        BenchError::Refused(words) | BenchError::Git(words) => words,
        BenchError::Adapter(e) => e.to_string(),
        other => other.to_string(),
    }
}

/// Result alias for `hx-bench`.
pub type Result<T> = std::result::Result<T, BenchError>;

/// The start of a text, at most this many bytes and no half character.
pub fn truncate_str_chars(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    &s[..idx]
}

/// How a program that every Mac has at `path` is started. On Linux it is found by the PATH.
pub fn usual(path: &'static str) -> &'static str {
    match cfg!(target_os = "macos") {
        true => path,
        false => path.rsplit('/').next().unwrap_or(path),
    }
}

/// A temporary folder that is gone when this value is.
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub fn new(prefix: &str) -> Result<Self> {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ts = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("hx-bench-{prefix}-{}-{ts}-{n}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = remove_tree_force(&self.path);
    }
}

/// Writes a file whole or not at all: beside it first, then under its name.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let beside = parent.join(format!(".{name}.tmp.{}.{n}", std::process::id()));
    let written = File::create(&beside).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    let written = written.and_then(|()| fs::rename(&beside, path));
    if written.is_err() {
        let _ = fs::remove_file(&beside);
    }
    Ok(written?)
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_write_bytes(path, &serde_json::to_vec_pretty(value)?)
}

/// Reads a file that an agent has written. It may be anything: what is no plain file, such as a
/// pipe that nobody writes to, or is larger than this, is an error and holds nobody up.
pub fn read_small_file(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    match read_start(path, max_bytes)? {
        (bytes, false) => Ok(bytes),
        _ => Err(io::Error::other("this is no small file")),
    }
}

/// The same, or its first `max_bytes` when it has more, and whether that is so.
pub fn read_start(path: &Path, max_bytes: u64) -> io::Result<(Vec<u8>, bool)> {
    let mut options = OpenOptions::new();
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = options.read(true).custom_flags(flags).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("this is no file"));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    let is_cut = bytes.len() as u64 > max_bytes;
    bytes.truncate(max_bytes as usize);
    Ok((bytes, is_cut))
}
