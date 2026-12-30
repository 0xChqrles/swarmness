//! The ledger of a goal: `events.jsonl`, which only grows and is the truth, files of any content
//! that are named by their SHA-256 (`blobs/`), and a view in SQLite that can be made again from
//! the events at any time (`docs/spec/records.md`).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::canonical::{is_valid_sha256_hex, sha256_hex, to_canonical_json};
use crate::charter::CharterState;
use crate::error::{HxCoreError, Result};

/// The version of the view, in `meta.schema`. A view of another version is made again.
pub const SCHEMA_VERSION: &str = "4";

/// Supported event envelope version.
pub const EVENT_FORMAT_VERSION: u32 = 1;

/// Who may write an event.
const WRITERS: &[&str] = &["supervisor", "runner", "owner"];

/// The events that hx writes. A ledger from before 2026-12-27 may hold others, by other writers
/// too: they stay in the file, and the view leaves them out.
const EVENTS: &[&str] = &[
    "ledger.repaired",
    "supervisor.started",
    "supervisor.stopped",
    "control.changed",
    "charter.recorded",
    "charter.changed",
    "message.said",
    "status.said",
    "task.changed",
    "version.kept",
    "session.changed",
    "instrument.set",
    "call.changed",
    "keeper.woken",
];

const SCHEMA_SQL: &str = r#"
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE state (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  since TEXT NOT NULL
);

CREATE TABLE goal (
  id      TEXT PRIMARY KEY,
  state   TEXT NOT NULL CHECK (state IN ('draft','active','done','ended','stopped')),
  charter TEXT NOT NULL
);
"#;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One event line in `ledger/events.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventRecord {
    pub v: u32,
    pub seq: u64,
    pub ts: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub by: String,
    pub data: Value,
}

/// Details of a torn last line repaired during `open` or `rebuild`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TornLineRepair {
    pub bytes: usize,
    pub fragment_blob: String,
    pub archive_path: PathBuf,
    pub repair_event_seq: u64,
}

type TaggedEvent = (EventRecord, String);

struct ParsedLog {
    events: Vec<TaggedEvent>, // (event, sha256 of line without trailing '\n')
    torn_last_line: Option<(usize, Vec<u8>)>, // (valid_prefix_byte_len, fragment_bytes)
}

/// The append-only ledger, its blobs, and the view.
pub struct Ledger {
    home_dir: PathBuf,
    events_path: PathBuf,
    blobs_dir: PathBuf,
    torn_dir: PathBuf,
    view_path: PathBuf,
    conn: Connection,
    last_seq: u64,
    last_line_hash: String,
    last_repair: Option<TornLineRepair>,
    read_only: bool,
}

impl Ledger {
    /// Opens (or initializes) the ledger under `home_dir`.
    ///
    /// - Detects and archives/truncates a torn last line in `events.jsonl`
    ///   (appending `ledger.repaired`, never guessing).
    /// - Rejects corruption earlier in `events.jsonl`.
    /// - Applies missing tail events to SQLite or rebuilds the view from event 1
    ///   on any `meta` mismatch or schema version difference.
    pub fn open(home_dir: &Path) -> Result<Self> {
        let ledger_dir = home_dir.join("ledger");
        let events_path = ledger_dir.join("events.jsonl");
        let blobs_dir = ledger_dir.join("blobs");
        let torn_dir = ledger_dir.join("torn");
        let view_path = ledger_dir.join("view.sqlite");

        fs::create_dir_all(&ledger_dir).map_err(|e| HxCoreError::io_path(&ledger_dir, e))?;
        fs::create_dir_all(&blobs_dir).map_err(|e| HxCoreError::io_path(&blobs_dir, e))?;

        let (events, repair) = scan_and_repair_log(&events_path, &blobs_dir, &torn_dir)?;

        let log_last_seq = events.last().map(|(e, _)| e.seq).unwrap_or(0);
        let log_last_hash = events.last().map(|(_, h)| h.clone()).unwrap_or_default();

        let (conn, needs_full_rebuild, catchup_from_seq) =
            inspect_or_create_view(&view_path, &events)?;

        let mut ledger = Self {
            home_dir: home_dir.to_path_buf(),
            events_path,
            blobs_dir,
            torn_dir,
            view_path,
            conn,
            last_seq: log_last_seq,
            last_line_hash: log_last_hash,
            last_repair: repair,
            read_only: false,
        };

        if needs_full_rebuild {
            ledger.recreate_view_from_events(&events)?;
        } else if catchup_from_seq < log_last_seq {
            for (ev, line_hash) in &events {
                if ev.seq > catchup_from_seq {
                    ledger.apply_event_in_tx(ev, line_hash)?;
                }
            }
        }

        Ok(ledger)
    }

    /// Opens an existing ledger in strictly read-only mode so CLI read commands and
    /// the TUI can inspect `view.sqlite` safely alongside a live supervisor.
    ///
    /// - Opens `ledger/view.sqlite` with `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`.
    /// - Never creates directories, never scans/repairs `events.jsonl`, and never writes to SQLite.
    /// - Refuses [`Ledger::append`], [`Ledger::rebuild`], and [`Ledger::store_blob`].
    pub fn open_read_only(home_dir: &Path) -> Result<Self> {
        let ledger_dir = home_dir.join("ledger");
        let events_path = ledger_dir.join("events.jsonl");
        let blobs_dir = ledger_dir.join("blobs");
        let torn_dir = ledger_dir.join("torn");
        let view_path = ledger_dir.join("view.sqlite");

        if !view_path.exists() {
            return Err(HxCoreError::io_path(
                &view_path,
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "ledger view.sqlite does not exist",
                ),
            ));
        }

        let conn = Connection::open_with_flags(
            &view_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_millis(500))?;
        let _ = conn.execute_batch("PRAGMA query_only = ON;");

        let last_seq = read_meta(&conn, "last_seq")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let last_line_hash = read_meta(&conn, "last_line_hash")
            .ok()
            .flatten()
            .unwrap_or_default();

        Ok(Self {
            home_dir: home_dir.to_path_buf(),
            events_path,
            blobs_dir,
            torn_dir,
            view_path,
            conn,
            last_seq,
            last_line_hash,
            last_repair: None,
            read_only: true,
        })
    }

    /// Returns the deployment home directory passed to [`Ledger::open`].
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Returns the path to `ledger/events.jsonl`.
    pub fn events_path(&self) -> &Path {
        &self.events_path
    }

    /// Returns the path to `ledger/blobs/`.
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Returns the path to `ledger/view.sqlite`.
    pub fn view_path(&self) -> &Path {
        &self.view_path
    }

    /// Returns details of any torn last line repaired on the most recent `open` or `rebuild`.
    pub fn last_repair(&self) -> Option<&TornLineRepair> {
        self.last_repair.as_ref()
    }

    /// Borrows the underlying SQLite connection.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Stores `bytes` in `ledger/blobs/<ab>/<sha256>` atomically and read-only.
    /// Returns the lowercase hexadecimal SHA-256 digest.
    pub fn store_blob(&self, bytes: &[u8]) -> Result<String> {
        if self.read_only {
            return Err(HxCoreError::Epistemic(
                "ledger is opened read-only; store_blob is not allowed".to_string(),
            ));
        }
        store_blob_in_dir(&self.blobs_dir, bytes)
    }

    /// Reads and integrity-checks a blob by its 64-character lowercase SHA-256 digest.
    pub fn read_blob(&self, sha256: &str) -> Result<Vec<u8>> {
        read_blob_from_dir(&self.blobs_dir, sha256)
    }

    /// Validates, stamps (`v: 1`, monotonic `seq`, harness UTC ISO-8601 `ts`),
    /// durably appends to `events.jsonl` (`fsync`), and updates the SQLite view.
    pub fn append(&mut self, event_type: &str, by: &str, data: Value) -> Result<EventRecord> {
        if self.read_only {
            return Err(HxCoreError::Epistemic(
                "ledger is opened read-only; append is not allowed".to_string(),
            ));
        }
        validate_writer(by)?;
        validate_event_type(event_type)?;
        if !data.is_object() {
            return Err(HxCoreError::InvalidEvent {
                event_type: event_type.to_string(),
                message: "event data must be a JSON object".to_string(),
            });
        }

        // Validate epistemic and schema rules BEFORE writing to events.jsonl.
        validate_event_rules(&self.conn, event_type, by, &data)?;

        let record = EventRecord {
            v: EVENT_FORMAT_VERSION,
            seq: self.last_seq + 1,
            ts: now_utc_iso8601(),
            event_type: event_type.to_string(),
            by: by.to_string(),
            data,
        };

        let line = serde_json::to_string(&record)?;
        let line_hash = sha256_hex(line.as_bytes());

        // Parse back from the serialized JSON line so SQLite receives the exact
        // bit-for-bit EventRecord that `rebuild()` will read from `events.jsonl`.
        let persisted: EventRecord = serde_json::from_str(&line)?;

        // Dry-run SQLite projection inside a rolled-back SAVEPOINT BEFORE writing
        // to events.jsonl so FK/UNIQUE/CHECK/field errors can never poison the log.
        {
            let mut sp = self.conn.savepoint()?;
            apply_event(&sp, &persisted)?;
            sp.rollback()?;
        }

        // Step 1: Append-first durable write to events.jsonl.
        append_line_durable(&self.events_path, &line)?;

        // Step 2: Update SQLite view in one transaction.
        self.apply_event_in_tx(&persisted, &line_hash)?;
        self.last_seq = persisted.seq;
        self.last_line_hash = line_hash;

        Ok(persisted)
    }

    /// Makes the view again from the first event on.
    pub fn rebuild(&mut self) -> Result<()> {
        if self.read_only {
            return Err(HxCoreError::Epistemic(
                "ledger is opened read-only; rebuild is not allowed".to_string(),
            ));
        }
        let (events, repair) =
            scan_and_repair_log(&self.events_path, &self.blobs_dir, &self.torn_dir)?;
        self.recreate_view_from_events(&events)?;
        self.last_seq = events.last().map(|(e, _)| e.seq).unwrap_or(0);
        self.last_line_hash = events.last().map(|(_, h)| h.clone()).unwrap_or_default();
        self.last_repair = repair;
        Ok(())
    }

    /// Whether the view is that of the events, and every blob that they name is there and whole.
    pub fn verify(&self) -> Result<bool> {
        let parsed = match parse_events_log(&self.events_path) {
            Ok(p) => p,
            Err(HxCoreError::Corruption { .. }) => return Ok(false),
            Err(e) => return Err(e),
        };
        if parsed.torn_last_line.is_some() {
            return Ok(false);
        }

        let log_last_seq = parsed.events.last().map(|(e, _)| e.seq).unwrap_or(0);
        let log_last_hash = parsed.events.last().map(|(_, h)| h.as_str()).unwrap_or("");

        let schema = read_meta(&self.conn, "schema")?;
        let meta_seq = read_meta(&self.conn, "last_seq")?;
        let meta_hash = read_meta(&self.conn, "last_line_hash")?;

        if schema.as_deref() != Some(SCHEMA_VERSION) {
            return Ok(false);
        }
        if meta_seq.as_deref() != Some(&log_last_seq.to_string()) {
            return Ok(false);
        }
        if meta_hash.as_deref() != Some(log_last_hash) {
            return Ok(false);
        }

        let mut named = parsed.events.iter().filter_map(|(ev, _)| blob_of(ev));
        Ok(!named.any(|hash| read_blob_from_dir(&self.blobs_dir, hash).is_err()))
    }

    pub fn all_events(&self) -> Result<Vec<EventRecord>> {
        let parsed = parse_events_log(&self.events_path)?;
        if parsed.torn_last_line.is_some() {
            return Err(HxCoreError::Corruption {
                line: parsed.events.len() + 1,
                message: "torn last line present in events.jsonl; run rebuild or reopen ledger"
                    .to_string(),
            });
        }
        Ok(parsed.events.into_iter().map(|(e, _)| e).collect())
    }

    fn recreate_view_from_events(&mut self, events: &[(EventRecord, String)]) -> Result<()> {
        // Close existing connection by replacing it with an in-memory placeholder before removing files.
        let placeholder = Connection::open_in_memory()?;
        let old_conn = std::mem::replace(&mut self.conn, placeholder);
        drop(old_conn);

        for suffix in ["", "-wal", "-shm", "-journal"] {
            let candidate = PathBuf::from(format!("{}{suffix}", self.view_path.display()));
            if candidate.exists() {
                fs::remove_file(&candidate).map_err(|e| HxCoreError::io_path(&candidate, e))?;
            }
        }

        let conn = Connection::open(&self.view_path)?;
        conn.execute_batch(SCHEMA_SQL)?;
        set_meta(&conn, "schema", SCHEMA_VERSION)?;
        set_meta(&conn, "last_seq", "0")?;
        set_meta(&conn, "last_line_hash", "")?;
        self.conn = conn;

        for (ev, line_hash) in events {
            self.apply_event_in_tx(ev, line_hash)?;
        }

        Ok(())
    }

    fn apply_event_in_tx(&mut self, ev: &EventRecord, line_hash: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        apply_event(&tx, ev)?;
        set_meta(&tx, "schema", SCHEMA_VERSION)?;
        set_meta(&tx, "last_seq", &ev.seq.to_string())?;
        set_meta(&tx, "last_line_hash", line_hash)?;
        tx.commit()?;
        Ok(())
    }
}

fn now_utc_iso8601() -> String {
    // Two events can come within one millisecond, and their order is read from this.
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

fn validate_writer(by: &str) -> Result<()> {
    if !WRITERS.contains(&by) {
        return Err(HxCoreError::InvalidEvent {
            event_type: "*".to_string(),
            message: format!("unknown writer '{by}'"),
        });
    }
    Ok(())
}

fn validate_event_type(event_type: &str) -> Result<()> {
    if !EVENTS.contains(&event_type) {
        return Err(HxCoreError::InvalidEvent {
            event_type: event_type.to_string(),
            message: format!("unknown event type '{event_type}'"),
        });
    }
    Ok(())
}

fn append_line_durable(path: &Path, line: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| HxCoreError::io_path(path, e))?;
    file.write_all(line.as_bytes())
        .map_err(|e| HxCoreError::io_path(path, e))?;
    file.write_all(b"\n")
        .map_err(|e| HxCoreError::io_path(path, e))?;
    file.sync_all().map_err(|e| HxCoreError::io_path(path, e))?;
    Ok(())
}

fn store_blob_in_dir(blobs_dir: &Path, bytes: &[u8]) -> Result<String> {
    let hash = sha256_hex(bytes);
    let sub_dir = blobs_dir.join(&hash[0..2]);
    let target = sub_dir.join(&hash);

    if target.exists() {
        let existing = fs::read(&target).map_err(|e| HxCoreError::io_path(&target, e))?;
        let existing_hash = sha256_hex(&existing);
        if existing_hash != hash {
            return Err(HxCoreError::BlobIntegrity {
                hash,
                message: format!("existing blob hashed to {existing_hash}"),
            });
        }
        return Ok(hash);
    }

    fs::create_dir_all(&sub_dir).map_err(|e| HxCoreError::io_path(&sub_dir, e))?;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sub_dir.join(format!(".tmp-{}-{}-{n}", &hash[..12], std::process::id()));

    {
        let mut f = File::create(&tmp_path).map_err(|e| HxCoreError::io_path(&tmp_path, e))?;
        f.write_all(bytes)
            .map_err(|e| HxCoreError::io_path(&tmp_path, e))?;
        f.sync_all()
            .map_err(|e| HxCoreError::io_path(&tmp_path, e))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o444);
        fs::set_permissions(&tmp_path, perms).map_err(|e| HxCoreError::io_path(&tmp_path, e))?;
    }

    if let Err(e) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        if target.exists() {
            let existing = fs::read(&target).map_err(|er| HxCoreError::io_path(&target, er))?;
            if sha256_hex(&existing) == hash {
                return Ok(hash);
            }
        }
        return Err(HxCoreError::io_path(&target, e));
    }

    Ok(hash)
}

fn read_blob_from_dir(blobs_dir: &Path, sha256: &str) -> Result<Vec<u8>> {
    if !is_valid_sha256_hex(sha256) {
        return Err(HxCoreError::BlobIntegrity {
            hash: sha256.to_string(),
            message: "blob hash must be 64 lowercase hex characters".to_string(),
        });
    }
    let path = blobs_dir.join(&sha256[0..2]).join(sha256);
    if !path.exists() {
        return Err(HxCoreError::BlobNotFound(sha256.to_string()));
    }
    let bytes = fs::read(&path).map_err(|e| HxCoreError::io_path(&path, e))?;
    let actual = sha256_hex(&bytes);
    if actual != sha256 {
        return Err(HxCoreError::BlobIntegrity {
            hash: sha256.to_string(),
            message: format!("content hash mismatch: expected {sha256}, got {actual}"),
        });
    }
    Ok(bytes)
}

/// Scans `events.jsonl`, rejecting any corruption earlier in the log and repairing
/// a torn last line (archiving to `ledger/torn/`, storing as blob, truncating, and
/// appending `ledger.repaired`).
fn scan_and_repair_log(
    events_path: &Path,
    blobs_dir: &Path,
    torn_dir: &Path,
) -> Result<(Vec<TaggedEvent>, Option<TornLineRepair>)> {
    let mut parsed = parse_events_log(events_path)?;

    let repair = if let Some((valid_prefix_len, fragment_bytes)) = parsed.torn_last_line {
        fs::create_dir_all(torn_dir).map_err(|e| HxCoreError::io_path(torn_dir, e))?;
        let ts_safe = Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ").to_string();
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let archive_path = torn_dir.join(format!("{ts_safe}-{n}.frag"));
        fs::write(&archive_path, &fragment_bytes)
            .map_err(|e| HxCoreError::io_path(&archive_path, e))?;

        let fragment_blob = store_blob_in_dir(blobs_dir, &fragment_bytes)?;

        // Truncate events.jsonl to valid prefix and fsync.
        {
            let file = OpenOptions::new()
                .write(true)
                .open(events_path)
                .map_err(|e| HxCoreError::io_path(events_path, e))?;
            file.set_len(valid_prefix_len as u64)
                .map_err(|e| HxCoreError::io_path(events_path, e))?;
            file.sync_all()
                .map_err(|e| HxCoreError::io_path(events_path, e))?;
        }

        // Append `ledger.repaired` event.
        let next_seq = parsed.events.last().map(|(e, _)| e.seq).unwrap_or(0) + 1;
        let repair_event = EventRecord {
            v: EVENT_FORMAT_VERSION,
            seq: next_seq,
            ts: now_utc_iso8601(),
            event_type: "ledger.repaired".to_string(),
            by: "supervisor".to_string(),
            data: json!({
                "fragment": fragment_blob,
                "bytes": fragment_bytes.len(),
            }),
        };
        let line = serde_json::to_string(&repair_event)?;
        let line_hash = sha256_hex(line.as_bytes());
        append_line_durable(events_path, &line)?;
        parsed.events.push((repair_event, line_hash));

        Some(TornLineRepair {
            bytes: fragment_bytes.len(),
            fragment_blob,
            archive_path,
            repair_event_seq: next_seq,
        })
    } else {
        None
    };

    Ok((parsed.events, repair))
}

fn parse_events_log(events_path: &Path) -> Result<ParsedLog> {
    if !events_path.exists() {
        return Ok(ParsedLog {
            events: Vec::new(),
            torn_last_line: None,
        });
    }

    let raw = fs::read(events_path).map_err(|e| HxCoreError::io_path(events_path, e))?;
    if raw.is_empty() {
        return Ok(ParsedLog {
            events: Vec::new(),
            torn_last_line: None,
        });
    }

    // Split raw bytes into (start_offset, line_bytes_without_newline, has_newline).
    let mut segments: Vec<(usize, &[u8], bool)> = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in raw.iter().enumerate() {
        if b == b'\n' {
            segments.push((start, &raw[start..idx], true));
            start = idx + 1;
        }
    }
    if start < raw.len() {
        segments.push((start, &raw[start..], false));
    }

    let total = segments.len();
    let mut events: Vec<TaggedEvent> = Vec::with_capacity(total);

    for (expected_seq, (idx, &(offset, line_bytes, has_newline))) in
        (1u64..).zip(segments.iter().enumerate())
    {
        let line_no = idx + 1;
        let is_last = idx + 1 == total;

        // A last line without a trailing newline is ALWAYS a torn write.
        if !has_newline {
            return Ok(ParsedLog {
                events,
                torn_last_line: Some((offset, raw[offset..].to_vec())),
            });
        }

        let line_str = match std::str::from_utf8(line_bytes) {
            Ok(s) => s,
            Err(e) => {
                if is_last {
                    return Ok(ParsedLog {
                        events,
                        torn_last_line: Some((offset, raw[offset..].to_vec())),
                    });
                }
                return Err(HxCoreError::Corruption {
                    line: line_no,
                    message: format!("invalid UTF-8: {e}"),
                });
            }
        };

        let record: EventRecord = match serde_json::from_str(line_str) {
            Ok(r) => r,
            Err(e) => {
                if is_last {
                    return Ok(ParsedLog {
                        events,
                        torn_last_line: Some((offset, raw[offset..].to_vec())),
                    });
                }
                return Err(HxCoreError::Corruption {
                    line: line_no,
                    message: format!("invalid event JSON: {e}"),
                });
            }
        };

        // Envelope invariants apply to every complete JSON line (never silently repaired).
        if record.v != EVENT_FORMAT_VERSION {
            return Err(HxCoreError::Corruption {
                line: line_no,
                message: format!("unsupported event version {}", record.v),
            });
        }
        if record.seq != expected_seq {
            return Err(HxCoreError::Corruption {
                line: line_no,
                message: format!(
                    "non-monotonic seq: expected {expected_seq}, found {}",
                    record.seq
                ),
            });
        }
        if !record.data.is_object() {
            return Err(HxCoreError::Corruption {
                line: line_no,
                message: "event data must be a JSON object".to_string(),
            });
        }

        let line_hash = sha256_hex(line_bytes);
        events.push((record, line_hash));
    }

    Ok(ParsedLog {
        events,
        torn_last_line: None,
    })
}

fn inspect_or_create_view(
    view_path: &Path,
    events: &[(EventRecord, String)],
) -> Result<(Connection, bool, u64)> {
    if !view_path.exists() {
        let conn = Connection::open(view_path)?;
        conn.execute_batch(SCHEMA_SQL)?;
        set_meta(&conn, "schema", SCHEMA_VERSION)?;
        set_meta(&conn, "last_seq", "0")?;
        set_meta(&conn, "last_line_hash", "")?;
        return Ok((conn, !events.is_empty(), 0));
    }

    let conn = match Connection::open(view_path) {
        Ok(c) => c,
        Err(_) => {
            let mem = Connection::open_in_memory()?;
            return Ok((mem, true, 0));
        }
    };
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");

    let schema = read_meta(&conn, "schema").ok().flatten();
    let last_seq_str = read_meta(&conn, "last_seq").ok().flatten();
    let last_hash = read_meta(&conn, "last_line_hash").ok().flatten();

    let (Some(schema), Some(last_seq_str), Some(last_hash)) = (schema, last_seq_str, last_hash)
    else {
        return Ok((conn, true, 0));
    };

    if schema != SCHEMA_VERSION {
        return Ok((conn, true, 0));
    }

    let Ok(meta_seq) = last_seq_str.parse::<u64>() else {
        return Ok((conn, true, 0));
    };

    let log_last_seq = events.last().map(|(e, _)| e.seq).unwrap_or(0);
    if meta_seq > log_last_seq {
        return Ok((conn, true, 0));
    }

    if meta_seq == 0 {
        if !last_hash.is_empty() {
            return Ok((conn, true, 0));
        }
        return Ok((conn, false, 0));
    }

    let idx = (meta_seq - 1) as usize;
    if events.get(idx).map(|(_, h)| h.as_str()) != Some(last_hash.as_str()) {
        return Ok((conn, true, 0));
    }

    Ok((conn, false, meta_seq))
}

fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Refuses what the view could not take, before it is written.
fn validate_event_rules(conn: &Connection, event_type: &str, by: &str, data: &Value) -> Result<()> {
    let owners = |what: &str| {
        if by == "owner" {
            return Ok(());
        }
        Err(HxCoreError::Epistemic(format!(
            "only 'owner' may {what} a charter, got by='{by}'"
        )))
    };
    match event_type {
        "charter.recorded" => {
            owners("record")?;
            req_str(data, "id", event_type)?;
            req_str(data, "charter", event_type)?;
            CharterState::parse(req_str(data, "state", event_type)?)?;
        }
        "charter.changed" => {
            owners("change")?;
            let id = req_str(data, "id", event_type)?;
            let now: Option<String> = conn
                .query_row("SELECT state FROM goal WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            let now = now.ok_or_else(|| HxCoreError::NotFound(format!("goal '{id}'")))?;
            let now = CharterState::parse(&now)?;
            let next = match opt_str(data, "state") {
                Some(next) => CharterState::parse(next)?,
                None => now,
            };
            let is_over = !matches!(now, CharterState::Draft | CharterState::Active);
            // Each time that it is opened again counts, so nobody does it twice.
            let is_twice = now == CharterState::Draft && opt_str(data, "state") == Some("draft");
            if is_over || is_twice || (next != now && !now.can_transition_to(next)) {
                return Err(HxCoreError::Epistemic(format!(
                    "goal '{id}' cannot go from '{}' to '{}'",
                    now.as_str(),
                    next.as_str()
                )));
            }
        }
        "control.changed" => {
            req_str(data, "control", event_type)?;
        }
        "message.said" | "task.changed" | "version.kept" | "session.changed" | "instrument.set"
        | "call.changed" | "keeper.woken" | "status.said" => {
            crate::keeper::validate_keeper_event(event_type, by, data)?;
        }
        _ => {}
    }
    Ok(())
}

/// Puts one event into the view.
fn apply_event(conn: &Connection, ev: &EventRecord) -> Result<()> {
    let (t, d, ts) = (ev.event_type.as_str(), &ev.data, ev.ts.as_str());
    match t {
        "charter.recorded" => {
            conn.execute(
                "INSERT INTO goal (id, state, charter) VALUES (?1, ?2, ?3)",
                params![
                    req_str(d, "id", t)?,
                    req_str(d, "state", t)?,
                    req_str(d, "charter", t)?
                ],
            )?;
        }
        "charter.changed" => {
            conn.execute(
                "UPDATE goal SET state = COALESCE(?2, state), charter = COALESCE(?3, charter) \
                 WHERE id = ?1",
                params![
                    req_str(d, "id", t)?,
                    opt_str(d, "state"),
                    opt_str(d, "charter")
                ],
            )?;
            let state = opt_str(d, "state");
            if state == Some(CharterState::Active.as_str()) {
                upsert_state(conn, crate::keeper::START_ROW, d, ts)?;
            } else if state == Some(CharterState::Draft.as_str()) {
                // The next start takes the row of the last one, which has to stay known.
                conn.execute(
                    "INSERT OR IGNORE INTO state (key, value, since) \
                     SELECT ?1 || since, value, since FROM state WHERE key = ?2",
                    params![crate::keeper::TURN_ROW, crate::keeper::START_ROW],
                )?;
                let key = format!("{}{ts}", crate::keeper::TURN_ROW);
                upsert_state(conn, &key, d, ts)?;
            }
        }
        "control.changed" => upsert_state(conn, req_str(d, "control", t)?, d, ts)?,
        "supervisor.started" | "supervisor.stopped" => upsert_state(conn, "supervisor", d, ts)?,
        // Only the last one counts, so it has one row and no id.
        "status.said" => {
            let row = crate::keeper::lay_over(None, t, d, ts);
            upsert_state(conn, crate::keeper::STATUS_ROW, &row, ts)?;
        }
        "message.said" | "task.changed" | "version.kept" | "session.changed" | "instrument.set"
        | "call.changed" | "keeper.woken" => {
            let key = crate::keeper::row_key(t, req_str(d, "id", t)?);
            let row: Option<String> = conn
                .query_row("SELECT value FROM state WHERE key = ?1", [&key], |r| {
                    r.get(0)
                })
                .optional()?;
            let row = row.map(|raw| serde_json::from_str(&raw)).transpose()?;
            upsert_state(conn, &key, &crate::keeper::lay_over(row, t, d, ts), ts)?;
        }
        // The rest is for whoever reads the file.
        _ => {}
    }
    Ok(())
}

fn upsert_state(conn: &Connection, key: &str, value: &Value, since: &str) -> Result<()> {
    let serialized = to_canonical_json(value)?;
    conn.execute(
        "INSERT INTO state (key, value, since) VALUES (?1, ?2, ?3) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, since = excluded.since",
        params![key, serialized, since],
    )?;
    Ok(())
}

fn blob_of(ev: &EventRecord) -> Option<&str> {
    let field = match ev.event_type.as_str() {
        "ledger.repaired" => "fragment",
        "charter.recorded" | "charter.changed" => "charter",
        _ => return None,
    };
    opt_str(&ev.data, field).filter(|hash| is_valid_sha256_hex(hash))
}

fn req_str<'a>(d: &'a Value, field: &str, event_type: &str) -> Result<&'a str> {
    d.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| HxCoreError::InvalidEvent {
            event_type: event_type.to_string(),
            message: format!("missing or non-string required field '{field}'"),
        })
}

fn opt_str<'a>(d: &'a Value, field: &str) -> Option<&'a str> {
    d.get(field).and_then(Value::as_str)
}
