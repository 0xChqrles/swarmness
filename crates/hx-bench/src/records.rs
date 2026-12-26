//! The folder of a goal and its ledger: for the engine, which writes it, and for a window, which
//! only reads.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hx_core::ledger::SCHEMA_VERSION;
use hx_core::{sha256_hex, Ledger};

use crate::common::{BenchError, Result, ScratchDir};

pub struct Records {
    home: PathBuf,
    ledger: Ledger,
}

impl Records {
    pub fn open(home: &Path) -> Result<Self> {
        Ok(Self {
            home: home.to_path_buf(),
            ledger: Ledger::open(home)?,
        })
    }

    pub fn home_dir(&self) -> &Path {
        &self.home
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn ledger_mut(&mut self) -> &mut Ledger {
        &mut self.ledger
    }
}

/// Whether an engine has this goal now. It asks for the lock and changes nothing.
pub fn is_engine_running(home: &Path) -> bool {
    let Ok(file) = File::open(home.join(LOCK)) else {
        return false;
    };
    let is_free = fs2::FileExt::try_lock_shared(&file).is_ok();
    if is_free {
        let _ = fs2::FileExt::unlock(&file);
    }
    !is_free
}

/// The file that the engine of a goal holds locked.
pub(crate) const LOCK: &str = "supervisor.lockfile";

/// A ledger opened read-only on a view that matched the log when it was opened. The scratch copy,
/// if one was needed, lives as long as this value.
pub struct VerifiedLedger {
    pub ledger: Ledger,
    _scratch: Option<ScratchDir>,
}

/// How long the view may trail the log while a writer is at work, before a scratch view is built.
const VIEW_CATCHES_UP: Duration = Duration::from_millis(300);

/// Opens the ledger for reading without ever writing in the folder of the goal: the view on disk
/// when it is of this version and matches `events.jsonl`, else a view made from a copy of the log
/// in a scratch folder. The blobs are read where they are in both cases.
pub fn open_verified_ledger(home: &Path) -> Result<VerifiedLedger> {
    let ledger_dir = home.join("ledger");
    let events_path = ledger_dir.join("events.jsonl");
    let start = Instant::now();
    loop {
        if let Ok(ledger) = Ledger::open_read_only(home) {
            match how_the_view_is(&ledger, &events_path)? {
                Match::Yes => {
                    return Ok(VerifiedLedger {
                        ledger,
                        _scratch: None,
                    })
                }
                Match::NotYet => {}
                // The engine of another version runs: its view never will.
                Match::Never => break,
            }
        }
        if start.elapsed() >= VIEW_CATCHES_UP || !is_engine_running(home) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut log = fs::read(&events_path).map_err(|e| unreadable(&events_path, e))?;
    // A last line still being written, or torn, is not an event.
    log.truncate(log.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
    let scratch = ScratchDir::new("ledger-ro")?;
    let copy = scratch.path().join("ledger");
    fs::create_dir_all(&copy)?;
    // The writer sets aside a line it cannot read. When it is the first one, this is no ledger.
    let first = log.split(|&b| b == b'\n').next().unwrap_or_default();
    if let Err(e) = serde_json::from_slice::<serde::de::IgnoredAny>(first) {
        if !log.is_empty() {
            return Err(unreadable(&events_path, e.into()));
        }
    }
    fs::write(copy.join("events.jsonl"), log)?;
    drop(Ledger::open(scratch.path())?);
    // Only now, so that the rebuild cannot reach the real blobs.
    fs::remove_dir_all(copy.join("blobs"))?;
    std::os::unix::fs::symlink(
        std::path::absolute(ledger_dir.join("blobs"))?,
        copy.join("blobs"),
    )?;
    Ok(VerifiedLedger {
        ledger: Ledger::open_read_only(scratch.path())?,
        _scratch: Some(scratch),
    })
}

fn unreadable(path: &Path, e: io::Error) -> BenchError {
    io::Error::new(e.kind(), format!("{}: {e}", path.display())).into()
}

enum Match {
    Yes,
    NotYet,
    Never,
}

/// Whether the view is of this version and holds exactly the events of the log.
fn how_the_view_is(ledger: &Ledger, events_path: &Path) -> Result<Match> {
    let meta = |key: &str| -> Option<String> {
        let ask = "SELECT value FROM meta WHERE key = ?1";
        let row = ledger.connection().query_row(ask, [key], |r| r.get(0));
        row.ok()
    };
    if meta("schema").is_some_and(|of| of != SCHEMA_VERSION) {
        return Ok(Match::Never);
    }
    let raw = match fs::read(events_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(unreadable(events_path, e)),
    };
    let mut lines = raw.split(|&b| b == b'\n').filter(|line| !line.is_empty());
    let count = lines.clone().count().to_string();
    let is_same_last = match lines.next_back() {
        // A torn last line is no event.
        Some(_) if !raw.ends_with(b"\n") => false,
        Some(last) => meta("last_line_hash") == Some(sha256_hex(last)),
        None => true,
    };
    let is_same = is_same_last && meta("last_seq") == Some(count);
    Ok(if is_same { Match::Yes } else { Match::NotYet })
}
