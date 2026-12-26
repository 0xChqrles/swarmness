//! Append-only event log, content-addressed SHA-256 blob store, 17-table SQLite
//! view, deterministic rebuild, and epistemic rule enforcement
//! (`docs/spec/02-data-model.md`, M0-02, M0-12, M0-T08).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
use crate::error::{HxCoreError, Result};

/// Current SQLite view schema version stored in `meta.schema`.
pub const SCHEMA_VERSION: &str = "3";

/// Keys of the `state` table that hold the optional `goal` of `series.opened` and
/// `verdict.recorded`, followed by the record's id. They are not columns, so that a view made
/// before the field existed stays readable without a rebuild ([`Ledger::open_read_only`]).
pub(crate) const SERIES_GOAL_KEY: &str = "series_goal:";
pub(crate) const VERDICT_GOAL_KEY: &str = "verdict_goal:";

/// Supported event envelope version.
pub const EVENT_FORMAT_VERSION: u32 = 1;

/// Allowed event writer parts (`docs/spec/02-data-model.md` §5.1).
pub const ALLOWED_WRITERS: &[&str] = &[
    "supervisor",
    "bench",
    "runner",
    "watcher",
    "release",
    "owner",
];

/// All known M0–M4 event types (`docs/spec/02-data-model.md` §5.2–5.9, §6).
pub const KNOWN_EVENT_TYPES: &[&str] = &[
    // §5.2 Ledger, supervisor and owner
    "ledger.opened",
    "ledger.repaired",
    "supervisor.started",
    "supervisor.stopped",
    "clock.jumped",
    "pack.loaded",
    "control.changed",
    "attest.recorded",
    "class.lowered",
    "class.changed",
    "doctor.recorded",
    "alert.sent",
    "heartbeat.sent",
    // §5.3 Questions
    "question.created",
    "question.changed",
    // §5.4 Legs, snapshots and requests
    "leg.started",
    "start.refused",
    "leg.changed",
    "leg.ended",
    "snapshot.committed",
    "request.received",
    "request.answered",
    // §5.5 Measuring
    "artifact.built",
    "artifact.checked",
    "series.opened",
    "job.created",
    "job.changed",
    "trial.recorded",
    "verdict.recorded",
    "freeze.changed",
    "base.changed",
    "piece.changed",
    "calibration.recorded",
    // §5.6 Claims
    "claim.added",
    "claim.changed",
    // §5.7 Quota
    "quota.sampled",
    "provider.changed",
    // §5.8 Public side and releases
    "bar.read",
    "public.seen",
    "public.copied",
    "prediction.recorded",
    "release.changed",
    // §5.9 Experiments
    "experiment.changed",
    // §6 Blobs
    "blob.dropped",
    // §12.3 M5 Goals, judges, anchors, ratings, actions and observations (D42–D58)
    "charter.recorded",
    "charter.changed",
    "plan.recorded",
    "judge.changed",
    "judge.tested",
    "exploit.changed",
    "anchors.recorded",
    "rating.recorded",
    "action.changed",
    "observation.recorded",
    // §13.2 M6 Strategic partner and owner loop (D59–D64)
    "strategist.woke",
    "strategist.noted",
    "proposal.changed",
    "debrief.recorded",
    // §14 A goal with a keeper and workers
    "message.said",
    "task.changed",
    "version.kept",
    "session.changed",
    "instrument.set",
    "call.changed",
    "keeper.woken",
];

/// Full 17-table SQLite schema (`docs/spec/02-data-model.md` §7 + §12.1 M0 D57 fields).
const SCHEMA_SQL: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE question (
  id             TEXT PRIMARY KEY,
  kind           TEXT NOT NULL CHECK (kind IN
                   ('account','build','lift','combine','measure-design','judge-build','break')),
  statement      TEXT NOT NULL,
  pool           TEXT,
  price          TEXT,
  target         REAL,
  class          TEXT NOT NULL CHECK (class IN ('open','private','sealed')),
  sealed_to      TEXT,
  card_allowance INTEGER NOT NULL,
  state          TEXT NOT NULL,
  origin         TEXT NOT NULL,
  unsteered      INTEGER NOT NULL DEFAULT 0,
  base           TEXT,
  goal           TEXT,
  judge          TEXT,
  sources        TEXT NOT NULL DEFAULT '[]',
  answer         TEXT,
  reason         TEXT,
  failures       INTEGER NOT NULL DEFAULT 0,
  pinned         INTEGER NOT NULL DEFAULT 0,
  created_at     TEXT NOT NULL,
  changed_at     TEXT NOT NULL,
  CHECK (class <> 'sealed' OR sealed_to IS NOT NULL)
);
CREATE INDEX question_state ON question (state, pinned);
CREATE INDEX question_pool  ON question (pool);

CREATE TABLE leg (
  id            TEXT PRIMARY KEY,
  question      TEXT REFERENCES question (id),
  purpose       TEXT NOT NULL DEFAULT 'work' CHECK (purpose IN ('work','grade')),
  job           TEXT,
  family        TEXT NOT NULL,
  provider      TEXT NOT NULL,
  model         TEXT NOT NULL,
  tool_version  TEXT NOT NULL,
  base          TEXT NOT NULL DEFAULT '',
  base_commit   TEXT NOT NULL DEFAULT '',
  brief_hash    TEXT NOT NULL DEFAULT '',
  succeeds      TEXT,
  session       TEXT,
  state         TEXT NOT NULL CHECK (state IN ('starting','running','waiting','closed','lost')),
  end_class     TEXT,
  started_at    TEXT NOT NULL,
  ended_at      TEXT,
  agent_seconds REAL,
  tokens        TEXT,
  quota_before  TEXT,
  quota_after   TEXT,
  commit_hash   TEXT,
  result_hash   TEXT,
  stream_hash   TEXT,
  raw_hash      TEXT
);
CREATE INDEX leg_question ON leg (question);
CREATE INDEX leg_state    ON leg (state, provider);

CREATE TABLE artifact (
  hash          TEXT PRIMARY KEY,
  commit_hash   TEXT NOT NULL,
  use           TEXT NOT NULL,
  exact         INTEGER,
  never_exact   INTEGER NOT NULL DEFAULT 0,
  toolchain     TEXT NOT NULL,
  flags         TEXT NOT NULL,
  checks        TEXT,
  expected_path TEXT,
  log_hash      TEXT,
  built_at      TEXT NOT NULL
);
CREATE INDEX artifact_commit ON artifact (commit_hash);

CREATE TABLE base (
  id              TEXT PRIMARY KEY,
  commit_hash     TEXT NOT NULL,
  artifact        TEXT NOT NULL REFERENCES artifact (hash),
  origin          TEXT NOT NULL CHECK (origin IN ('public','ours')),
  lineage         TEXT NOT NULL,
  parent          TEXT,
  pieces          TEXT NOT NULL DEFAULT '[]',
  verdict         TEXT,
  class           TEXT NOT NULL,
  owner_confirmed INTEGER NOT NULL DEFAULT 0,
  audit           TEXT,
  since           TEXT NOT NULL
);

CREATE TABLE series (
  id               TEXT PRIMARY KEY,
  use              TEXT NOT NULL,
  question         TEXT,
  leg              TEXT,
  request          TEXT,
  base             TEXT NOT NULL REFERENCES base (id),
  base_artifact    TEXT NOT NULL,
  artifact         TEXT NOT NULL REFERENCES artifact (hash),
  evaluator_id     TEXT NOT NULL,
  protocol_version INTEGER NOT NULL,
  judge_lock       TEXT NOT NULL CHECK (length(judge_lock) > 0),
  removes          TEXT,
  blind_spot       TEXT,
  opened_at        TEXT NOT NULL
);
CREATE INDEX series_artifact ON series (artifact);
CREATE INDEX series_question ON series (question);

CREATE TABLE job (
  id               TEXT PRIMARY KEY,
  series           TEXT NOT NULL REFERENCES series (id),
  state            TEXT NOT NULL CHECK (state IN
                     ('queued','building','checking','ready','running','done','refused','void')),
  priority         INTEGER NOT NULL,
  commit_hash      TEXT NOT NULL,
  arms             TEXT,
  run_order        TEXT,
  evaluator_id     TEXT NOT NULL,
  protocol_version INTEGER NOT NULL,
  created_at       TEXT NOT NULL,
  started_at       TEXT,
  ended_at         TEXT,
  wait_s           REAL,
  held_s           REAL,
  foreign_seen     TEXT,
  fault            TEXT,
  raw_hash         TEXT
);
CREATE INDEX job_queue  ON job (state, priority, created_at);
CREATE INDEX job_series ON job (series);

CREATE TABLE trial (
  id             TEXT PRIMARY KEY,
  job            TEXT NOT NULL REFERENCES job (id),
  idx            INTEGER NOT NULL,
  arm            TEXT NOT NULL,
  role           TEXT NOT NULL,
  artifact       TEXT NOT NULL,
  lead_in        INTEGER NOT NULL,
  interrupted    INTEGER NOT NULL DEFAULT 0,
  score          REAL,
  process_age_s  REAL,
  setup_s        REAL,
  path           TEXT,
  start_temp_c   REAL,
  seconds        REAL,
  counters       TEXT,
  telemetry_hash TEXT,
  pair           TEXT,
  half           TEXT,
  grades_hash    TEXT,
  slot           INTEGER,
  action         TEXT,
  started_at     TEXT,
  UNIQUE (job, idx)
);
CREATE INDEX trial_artifact ON trial (artifact);

CREATE TABLE verdict (
  id                TEXT PRIMARY KEY,
  series            TEXT NOT NULL REFERENCES series (id),
  outcome           TEXT NOT NULL CHECK (outcome IN
                      ('continue','accepted','worse','stopped','level','unresolved','rider')),
  mean              REAL NOT NULL,
  se                REAL NOT NULL,
  jobs_used         INTEGER NOT NULL,
  jobs              TEXT NOT NULL,
  plan              TEXT NOT NULL,
  protocol_version  INTEGER NOT NULL,
  judge_lock        TEXT NOT NULL CHECK (length(judge_lock) > 0),
  origin            TEXT NOT NULL CHECK (origin IN ('measured','graded','observed','owner')),
  rung              TEXT CHECK (rung IS NULL OR rung IN ('outcome','leading','local')),
  tripwire          TEXT,
  audit_author      INTEGER NOT NULL DEFAULT 0,
  author_overlap    INTEGER NOT NULL DEFAULT 0,
  single_family     INTEGER NOT NULL DEFAULT 0,
  mechanism_unknown INTEGER NOT NULL DEFAULT 0,
  at                TEXT NOT NULL,
  UNIQUE (series, jobs_used)
);

CREATE TABLE claim (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL CHECK (kind IN ('price','closure','fact','card','note','issue')),
  statement     TEXT NOT NULL,
  origin        TEXT NOT NULL CHECK (origin IN
                  ('measured','derived','read','guessed','observed','graded','owner')),
  written_by    TEXT NOT NULL,
  leg           TEXT,
  evidence      TEXT NOT NULL DEFAULT '[]',
  base          TEXT,
  scope         TEXT,
  topics        TEXT NOT NULL DEFAULT '[]',
  class         TEXT NOT NULL CHECK (class IN ('open','private','sealed')),
  sealed_to     TEXT,
  source_line   TEXT,
  stale         INTEGER NOT NULL DEFAULT 0,
  embargo       TEXT,
  reopened_by   TEXT,
  withdrawn     INTEGER NOT NULL DEFAULT 0,
  removed       TEXT,
  value         REAL,
  se            REAL,
  jobs          INTEGER,
  pool          TEXT,
  form          TEXT,
  killed_by     TEXT,
  depends_on    TEXT,
  verdict       TEXT,
  mechanism     TEXT,
  count_behind  TEXT,
  cheapest_test TEXT,
  judge         TEXT,
  stage         TEXT,
  direction     TEXT CHECK (direction IS NULL OR direction IN ('over','under')),
  added_at      TEXT NOT NULL,
  CHECK (origin <> 'measured' OR written_by = 'bench'),
  CHECK (origin <> 'graded'   OR written_by = 'bench'),
  CHECK (origin <> 'observed' OR written_by = 'watcher'),
  CHECK (origin <> 'owner'    OR written_by = 'owner'),
  CHECK (class <> 'sealed' OR sealed_to IS NOT NULL),
  CHECK (kind <> 'price'   OR (removed IS NOT NULL AND value IS NOT NULL)),
  CHECK (kind <> 'closure' OR (form IS NOT NULL AND killed_by IS NOT NULL
                               AND base IS NOT NULL AND scope IS NOT NULL)),
  CHECK (kind <> 'issue'   OR (judge IS NOT NULL AND stage IS NOT NULL AND direction IS NOT NULL))
);
CREATE INDEX claim_kind ON claim (kind, stale);
CREATE INDEX claim_pool ON claim (pool);

CREATE TABLE quota_sample (
  provider    TEXT NOT NULL,
  win         TEXT NOT NULL,
  used        REAL NOT NULL CHECK (used >= 0),
  resets_at   TEXT,
  source      TEXT NOT NULL,
  leg         TEXT,
  plannable   INTEGER NOT NULL DEFAULT 1,
  observed_at TEXT NOT NULL,
  seq         INTEGER PRIMARY KEY
);
CREATE INDEX quota_latest ON quota_sample (provider, win, observed_at);

CREATE TABLE calibration (
  id            TEXT PRIMARY KEY,
  lineage       TEXT NOT NULL,
  evaluator_id  TEXT NOT NULL,
  local_mean    REAL NOT NULL,
  official_mean REAL NOT NULL,
  offset_value  REAL NOT NULL,
  error         REAL NOT NULL CHECK (error > 0),
  trees         TEXT NOT NULL DEFAULT '[]',
  series        TEXT NOT NULL DEFAULT '[]',
  conditions    TEXT,
  kind          TEXT NOT NULL DEFAULT 'offset' CHECK (kind IN ('offset','relation')),
  from_metric   TEXT,
  to_metric     TEXT,
  slope         REAL,
  intercept     REAL,
  residual      REAL,
  points        INTEGER,
  state         TEXT CHECK (state IS NULL OR state IN ('unproven','proven','stale')),
  at            TEXT NOT NULL
);
CREATE INDEX calibration_latest ON calibration (lineage, evaluator_id, at);

CREATE TABLE request (
  leg         TEXT NOT NULL,
  id          TEXT NOT NULL,
  verb        TEXT NOT NULL,
  body_hash   TEXT NOT NULL,
  status      TEXT NOT NULL,
  answer      TEXT NOT NULL,
  received_at TEXT NOT NULL,
  answered_at TEXT,
  PRIMARY KEY (leg, id)
);

CREATE TABLE state (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  since TEXT NOT NULL
);

CREATE TABLE public_item (
  id         TEXT PRIMARY KEY,
  tree       TEXT NOT NULL,
  lineage    TEXT,
  parent     TEXT,
  first_seen TEXT NOT NULL,
  scores     TEXT NOT NULL DEFAULT '[]',
  pieces     TEXT NOT NULL DEFAULT '[]',
  note_hash  TEXT,
  first_copy TEXT
);
CREATE UNIQUE INDEX public_item_tree ON public_item (tree);

CREATE TABLE piece (
  id         TEXT PRIMARY KEY,
  state      TEXT NOT NULL CHECK (state IN ('provisional','confirmed','rider','dropped','released')),
  question   TEXT,
  patch_hash TEXT NOT NULL,
  switch     TEXT NOT NULL,
  value      REAL,
  se         REAL,
  base       TEXT,
  verdict    TEXT,
  class      TEXT NOT NULL,
  sealed_to  TEXT,
  changed_at TEXT NOT NULL
);

CREATE TABLE release (
  id                 TEXT PRIMARY KEY,
  tree               TEXT NOT NULL,
  state              TEXT NOT NULL CHECK (state IN
                       ('staged','approved','sent','accepted','refused','unknown')),
  chance             REAL,
  approval           TEXT,
  export_report_hash TEXT,
  official_id        TEXT,
  result             TEXT,
  changed_at         TEXT NOT NULL
);
CREATE INDEX release_tree ON release (tree);

-- M5 tables (docs/spec/02-data-model.md §12.5)
CREATE TABLE goal (
  id         TEXT PRIMARY KEY,
  state      TEXT NOT NULL CHECK (state IN ('draft','active','done','ended','stopped')),
  charter    TEXT NOT NULL,
  done_rule  TEXT,
  class      TEXT NOT NULL CHECK (class IN ('open','private','sealed')),
  horizon    TEXT,
  created_at TEXT NOT NULL,
  changed_at TEXT NOT NULL
);

CREATE TABLE plan (
  id        TEXT PRIMARY KEY,
  goal      TEXT NOT NULL REFERENCES goal (id),
  kind      TEXT NOT NULL CHECK (kind IN ('program','pairwise','blocks')),
  plan_hash TEXT NOT NULL,
  leg       TEXT,
  valid     INTEGER NOT NULL,
  costs     TEXT,
  at        TEXT NOT NULL
);

CREATE TABLE judge (
  id             TEXT PRIMARY KEY,
  goal           TEXT NOT NULL REFERENCES goal (id),
  version        INTEGER NOT NULL,
  kind           TEXT NOT NULL CHECK (kind IN ('program','pairwise','blocks')),
  state          TEXT NOT NULL CHECK (state IN
                   ('proposed','building','tested','locked','superseded','rejected')),
  plan           TEXT,
  lock_hash      TEXT,
  report_hash    TEXT,
  audit_uses     INTEGER NOT NULL DEFAULT 0,
  audit_uses_max INTEGER,
  supersedes     TEXT,
  changed_at     TEXT NOT NULL,
  UNIQUE (goal, version)
);
CREATE INDEX judge_lock_idx ON judge (lock_hash);

CREATE TABLE exploit (
  id          TEXT PRIMARY KEY,
  judge       TEXT NOT NULL REFERENCES judge (id),
  state       TEXT NOT NULL CHECK (state IN ('open','guarded','declared')),
  mechanism   TEXT NOT NULL,
  commit_hash TEXT,
  guarded_by  TEXT
);
CREATE INDEX exploit_judge_state ON exploit (judge, state);

CREATE TABLE anchor_set (
  id       TEXT PRIMARY KEY,
  goal     TEXT NOT NULL REFERENCES goal (id),
  set_hash TEXT NOT NULL,
  items    TEXT NOT NULL,
  pairs    TEXT NOT NULL,
  at       TEXT NOT NULL
);

CREATE TABLE rating (
  set_id   TEXT NOT NULL,
  pair     TEXT NOT NULL,
  seq      INTEGER NOT NULL,
  choice   TEXT NOT NULL CHECK (choice IN ('a','b','tie')),
  use      TEXT NOT NULL CHECK (use IN ('test','fit','retest','audit','fresh','promotion')),
  rated_at TEXT NOT NULL,
  PRIMARY KEY (set_id, pair, seq)
);

CREATE TABLE action (
  id         TEXT PRIMARY KEY,
  goal       TEXT NOT NULL,
  type       TEXT NOT NULL,
  mode       TEXT NOT NULL CHECK (mode IN ('manual','interface')),
  payload    TEXT NOT NULL,
  state      TEXT NOT NULL CHECK (state IN
               ('staged','approved','sent','handed','done','refused','unknown')),
  job        TEXT,
  slot       INTEGER,
  outside_id TEXT,
  approval   TEXT,
  canary     INTEGER NOT NULL DEFAULT 0,
  changed_at TEXT NOT NULL,
  UNIQUE (payload)
);

CREATE TABLE observation (
  id          TEXT PRIMARY KEY,
  metric      TEXT NOT NULL,
  value       REAL NOT NULL,
  source      TEXT NOT NULL CHECK (source IN ('interface','import')),
  action      TEXT,
  horizon_s   INTEGER,
  unexplained INTEGER NOT NULL DEFAULT 0,
  read_at     TEXT NOT NULL
);

-- M6 tables (docs/spec/02-data-model.md §13.3)
CREATE TABLE proposal (
  id         TEXT PRIMARY KEY,
  goal       TEXT NOT NULL REFERENCES goal (id),
  run        TEXT,
  action     TEXT NOT NULL CHECK (action IN ('ask','pin','drop','reopen','route')),
  state      TEXT NOT NULL CHECK (state IN ('staged','accepted','rejected','expired','refused')),
  payload    TEXT NOT NULL,
  question   TEXT,
  reason     TEXT,
  created_at TEXT NOT NULL,
  changed_at TEXT NOT NULL
);
CREATE INDEX proposal_goal_state ON proposal (goal, state);

CREATE TABLE strategist_run (
  id            TEXT PRIMARY KEY,
  goal          TEXT NOT NULL REFERENCES goal (id),
  trigger       TEXT NOT NULL CHECK (trigger IN ('talk','digest','event')),
  provider      TEXT NOT NULL,
  model         TEXT NOT NULL,
  notebook_hash TEXT,
  digest_hash   TEXT,
  tokens        TEXT,
  started_at    TEXT NOT NULL,
  ended_at      TEXT
);
CREATE INDEX strategist_run_goal ON strategist_run (goal, started_at);

CREATE TABLE debrief (
  id              TEXT PRIMARY KEY,
  leg             TEXT NOT NULL REFERENCES leg (id),
  mode            TEXT NOT NULL CHECK (mode IN ('resume','fallback')),
  provider        TEXT NOT NULL,
  transcript_hash TEXT NOT NULL,
  started_at      TEXT NOT NULL,
  ended_at        TEXT
);
CREATE INDEX debrief_leg ON debrief (leg, started_at);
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

/// Difference detected when replaying a stored verdict through `hx_judge::judge`
/// (`docs/spec/02-data-model.md` §4, M0-T08).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerdictReplayMismatch {
    pub verdict_id: String,
    pub series_id: String,
    pub detail: String,
}

/// Summary returned by [`Ledger::rebuild`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RebuildReport {
    pub events_replayed: usize,
    pub last_seq: u64,
    pub last_line_hash: String,
    pub torn_line: Option<TornLineRepair>,
    pub verdict_mismatches: Vec<VerdictReplayMismatch>,
}

type TaggedEvent = (EventRecord, String);

struct ParsedLog {
    events: Vec<TaggedEvent>, // (event, sha256 of line without trailing '\n')
    torn_last_line: Option<(usize, Vec<u8>)>, // (valid_prefix_byte_len, fragment_bytes)
}

/// The append-only ledger, SHA-256 blob store, and derived 17-table SQLite view.
pub struct Ledger {
    home_dir: PathBuf,
    events_path: PathBuf,
    blobs_dir: PathBuf,
    torn_dir: PathBuf,
    view_path: PathBuf,
    conn: Connection,
    last_seq: u64,
    last_line_hash: String,
    id_counters: RefCell<HashMap<String, u64>>,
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
            id_counters: RefCell::new(HashMap::new()),
            last_repair: repair,
            read_only: false,
        };

        if needs_full_rebuild {
            ledger.recreate_view_from_events(&events)?;
        } else if catchup_from_seq < log_last_seq {
            for (ev, line_hash) in &events {
                if ev.seq > catchup_from_seq {
                    validate_event_rules(&ledger.conn, &ev.event_type, &ev.by, &ev.data)?;
                    ledger.apply_event_in_tx(ev, line_hash)?;
                }
            }
        }

        ledger.seed_id_counters(&events);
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
            id_counters: RefCell::new(HashMap::new()),
            last_repair: None,
            read_only: true,
        })
    }

    /// Returns `true` if this ledger handle was opened via [`Ledger::open_read_only`].
    pub fn is_read_only(&self) -> bool {
        self.read_only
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

    /// Allocates the next monotonic identifier for `prefix` (e.g. `"j"` -> `"j1"`, `"j2"`, ...).
    /// Never reuses an identifier within the ledger.
    pub fn next_id(&self, prefix: &str) -> Result<String> {
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(HxCoreError::InvalidEvent {
                event_type: "next_id".to_string(),
                message: format!("invalid id prefix '{prefix}': expected lowercase ASCII letters"),
            });
        }
        let mut counters = self.id_counters.borrow_mut();
        let next = counters.entry(prefix.to_string()).or_insert(0);
        *next += 1;
        Ok(format!("{prefix}{}", *next))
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
            ts: now_utc_iso8601_ms(),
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
        self.observe_event_ids(&persisted);

        Ok(persisted)
    }

    /// Deletes `view.sqlite` and rebuilds all 17 tables from `events.jsonl` from event 1.
    /// Detects and repairs a torn last line (recording `ledger.repaired`); rejects earlier corruption.
    /// Runs `hx_judge::judge` replay verification over every stored verdict (`02-data-model.md` §4).
    pub fn rebuild(&mut self) -> Result<RebuildReport> {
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
        self.last_repair = repair.clone();
        self.seed_id_counters(&events);

        let verdict_mismatches = self.verify_verdicts_replay()?;

        Ok(RebuildReport {
            events_replayed: events.len(),
            last_seq: self.last_seq,
            last_line_hash: self.last_line_hash.clone(),
            torn_line: repair,
            verdict_mismatches,
        })
    }

    /// Replays every stored verdict through `hx_judge::judge(trials, plan)` and reports
    /// any difference between the stored verdict and the replayed verdict (`02-data-model.md` §4).
    pub fn verify_verdicts_replay(&self) -> Result<Vec<VerdictReplayMismatch>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, series, outcome, mean, se, jobs, plan \
             FROM verdict ORDER BY id ASC",
        )?;
        let rows: Vec<(String, String, String, f64, f64, String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut mismatches = Vec::new();
        for (verdict_id, series_id, stored_outcome, stored_mean, stored_se, jobs_json, plan_json) in
            rows
        {
            let mut stored_jobs: Vec<String> = match serde_json::from_str(&jobs_json) {
                Ok(j) => j,
                Err(e) => {
                    mismatches.push(VerdictReplayMismatch {
                        verdict_id,
                        series_id,
                        detail: format!("invalid stored jobs JSON: {e}"),
                    });
                    continue;
                }
            };
            stored_jobs.sort();

            let plan: hx_judge::VerdictPlan = match serde_json::from_str(&plan_json) {
                Ok(p) => p,
                Err(e) => {
                    mismatches.push(VerdictReplayMismatch {
                        verdict_id,
                        series_id,
                        detail: format!("invalid stored VerdictPlan JSON: {e}"),
                    });
                    continue;
                }
            };

            let trials = self.trials_for_jobs(&stored_jobs)?;
            let replayed = hx_judge::judge(&trials, &plan);

            let mut diffs = Vec::new();
            if replayed.outcome.as_str() != stored_outcome {
                diffs.push(format!(
                    "outcome stored='{}' replayed='{}'",
                    stored_outcome,
                    replayed.outcome.as_str()
                ));
            }
            match replayed.mean {
                Some(m) if (m - stored_mean).abs() <= 1e-9 => {}
                other => diffs.push(format!("mean stored={stored_mean} replayed={other:?}")),
            }
            match replayed.se {
                Some(s) if (s - stored_se).abs() <= 1e-9 => {}
                other => diffs.push(format!("se stored={stored_se} replayed={other:?}")),
            }
            if replayed.jobs != stored_jobs {
                diffs.push(format!(
                    "jobs stored={stored_jobs:?} replayed={:?}",
                    replayed.jobs
                ));
            }

            if !diffs.is_empty() {
                mismatches.push(VerdictReplayMismatch {
                    verdict_id,
                    series_id,
                    detail: diffs.join("; "),
                });
            }
        }

        Ok(mismatches)
    }

    /// Loads stored trials for a list of job IDs into `hx_judge::TrialInput` rows.
    pub fn trials_for_jobs(&self, job_ids: &[String]) -> Result<Vec<hx_judge::TrialInput>> {
        if job_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut stmt = self.conn.prepare(
            "SELECT t.job, t.idx, t.arm, t.role, t.score, t.lead_in, t.interrupted, \
                    j.state, j.fault, t.artifact, t.started_at, t.pair \
             FROM trial t JOIN job j ON t.job = j.id \
             WHERE t.job = ?1 ORDER BY t.idx ASC",
        )?;
        for job_id in job_ids {
            let mut rows = stmt.query([job_id])?;
            while let Some(row) = rows.next()? {
                // Preserve `score IS NULL` trials (e.g. interrupted or trace runs) as `f64::NAN`
                // so `hx_judge` sees `interrupted`/`role` and excludes the job deterministically.
                let score = row.get::<_, Option<f64>>(4)?.unwrap_or(f64::NAN);
                let role_str: String = row.get(3)?;
                let state_str: String = row.get(7)?;
                let Some(role) = parse_judge_role(&role_str) else {
                    continue;
                };
                let arm_raw: String = row.get(2)?;
                let pair_opt: Option<String> = row.get(11)?;
                let arm = if matches!(role, hx_judge::ArmRole::HalfA | hx_judge::ArmRole::HalfB) {
                    pair_opt.unwrap_or(arm_raw)
                } else {
                    arm_raw
                };
                out.push(hx_judge::TrialInput {
                    job_id: row.get(0)?,
                    index: row.get::<_, i64>(1)? as u32,
                    arm,
                    role,
                    score,
                    lead_in: row.get::<_, i64>(5)? != 0,
                    interrupted: row.get::<_, i64>(6)? != 0,
                    job_state: parse_judge_job_state(&state_str),
                    job_fault: row.get(8)?,
                    artifact: row.get(9)?,
                    at: row.get(10)?,
                });
            }
        }
        Ok(out)
    }

    /// Loads all trials belonging to `series_id` into `hx_judge::TrialInput` rows.
    pub fn trials_for_series(&self, series_id: &str) -> Result<Vec<hx_judge::TrialInput>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM job WHERE series = ?1 ORDER BY created_at ASC, id ASC")?;
        let job_ids: Vec<String> = stmt
            .query_map([series_id], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        self.trials_for_jobs(&job_ids)
    }

    /// Computes the ordered null history `c_j` across all `done` jobs on
    /// `(evaluator_id, protocol_version)` (`04-measuring-service.md` §8.3 & §17.2).
    ///
    /// Supports both three-arm (`Arms`) jobs (`c_j = mean(copy) - mean(base)`) and
    /// M5 pairwise (`Halves`) jobs (`c_j = mean_pairs((half_a - half_b) / 2)`).
    pub fn null_history(&self, evaluator_id: &str, protocol_version: i64) -> Result<Vec<f64>> {
        self.null_history_where(evaluator_id, protocol_version, None)
    }

    /// The state of a goal, or `None` if the ledger does not hold it.
    pub fn goal_state(&self, goal: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT state FROM goal WHERE id = ?1", [goal], |r| r.get(0))
            .optional()?)
    }

    /// The locked judge of a goal: its id, kind and lock hash. An old ledger may hold several
    /// locked versions; the last one counts.
    pub fn locked_judge_of(&self, goal: &str) -> Result<Option<(String, String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, kind, COALESCE(lock_hash, '') FROM judge \
                 WHERE goal = ?1 AND state = 'locked' ORDER BY version DESC LIMIT 1",
                [goal],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    /// The commit that an earlier judge of `goal` accepted last, while its locked judge has given
    /// no verdict on it (`11-goals-and-judges.md` §7.5, point 3).
    pub fn best_not_judged_again(&self, goal: &str) -> Result<Option<String>> {
        let Some((_, _, lock)) = self.locked_judge_of(goal)? else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.artifact, a.commit_hash FROM verdict v \
             JOIN series s ON v.series = s.id JOIN artifact a ON a.hash = s.artifact \
             WHERE v.outcome = 'accepted' ORDER BY v.at DESC, v.rowid DESC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (series, artifact, commit): (String, String, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            if crate::charter::goal_for_series(&self.conn, &series)?.as_deref() != Some(goal) {
                continue;
            }
            let judged: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM verdict v JOIN series s ON v.series = s.id \
                 WHERE v.judge_lock = ?1 AND s.artifact = ?2 AND v.outcome <> 'continue')",
                params![lock, artifact],
                |r| r.get(0),
            )?;
            return Ok((!judged).then_some(commit));
        }
        Ok(None)
    }

    /// The pieces of a goal that were confirmed since the last base that the owner confirmed: under
    /// a new judge they are provisional again (`11-goals-and-judges.md` §7.5, point 4).
    pub fn confirmed_pieces_since_owner_base(&self, goal: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id FROM piece p JOIN question q ON p.question = q.id \
             WHERE p.state = 'confirmed' AND q.goal = ?1 AND p.changed_at > COALESCE( \
                 (SELECT max(since) FROM base WHERE owner_confirmed = 1), '') ORDER BY p.id",
        )?;
        let rows = stmt.query_map([goal], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The null history of one judge: only the jobs of series under this lock
    /// (`11-goals-and-judges.md` §7.5, `04-measuring-service.md` §12).
    pub fn null_history_under_lock(
        &self,
        evaluator_id: &str,
        protocol_version: i64,
        judge_lock: &str,
    ) -> Result<Vec<f64>> {
        self.null_history_where(evaluator_id, protocol_version, Some(judge_lock))
    }

    fn null_history_where(
        &self,
        evaluator_id: &str,
        protocol_version: i64,
        judge_lock: Option<&str>,
    ) -> Result<Vec<f64>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM job \
             WHERE evaluator_id = ?1 AND protocol_version = ?2 AND state = 'done' \
               AND (?3 IS NULL OR series IN (SELECT id FROM series WHERE judge_lock = ?3)) \
             ORDER BY created_at ASC, id ASC",
        )?;
        let job_ids: Vec<String> = stmt
            .query_map(params![evaluator_id, protocol_version, judge_lock], |r| {
                r.get(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut diffs = Vec::new();
        for job_id in job_ids {
            let trials = self.trials_for_jobs(std::slice::from_ref(&job_id))?;
            let is_halves = trials
                .iter()
                .any(|t| matches!(t.role, hx_judge::ArmRole::HalfA | hx_judge::ArmRole::HalfB));
            let (summaries, _) = if is_halves {
                hx_judge::summarize_halves_jobs(&trials)
            } else {
                hx_judge::summarize_jobs(&trials)
            };
            if let Some(summary) = summaries.into_iter().next() {
                diffs.push(summary.c);
            }
        }
        Ok(diffs)
    }

    /// Computes the ordered null history `c_j` using an explicit [`hx_judge::ReduceKind`].
    pub fn null_history_for_reduce(
        &self,
        evaluator_id: &str,
        protocol_version: i64,
        reduce: hx_judge::ReduceKind,
    ) -> Result<Vec<f64>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM job \
             WHERE evaluator_id = ?1 AND protocol_version = ?2 AND state = 'done' \
             ORDER BY created_at ASC, id ASC",
        )?;
        let job_ids: Vec<String> = stmt
            .query_map(params![evaluator_id, protocol_version], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut diffs = Vec::new();
        for job_id in job_ids {
            let trials = self.trials_for_jobs(std::slice::from_ref(&job_id))?;
            let (summaries, _) = match reduce {
                hx_judge::ReduceKind::Arms => hx_judge::summarize_jobs(&trials),
                hx_judge::ReduceKind::Halves => hx_judge::summarize_halves_jobs(&trials),
            };
            if let Some(summary) = summaries.into_iter().next() {
                diffs.push(summary.c);
            }
        }
        Ok(diffs)
    }

    /// Returns the most recent offset calibration record for `(lineage, evaluator_id)` if calibrated.
    pub fn latest_calibration(
        &self,
        lineage: &str,
        evaluator_id: &str,
    ) -> Result<Option<hx_judge::CalibrationRecord>> {
        struct CalRow {
            lineage: String,
            evaluator_id: String,
            local_mean: f64,
            official_mean: f64,
            offset: f64,
            error: f64,
            trees_json: String,
            series_json: String,
        }
        let row: Option<CalRow> = self
            .conn
            .query_row(
                "SELECT lineage, evaluator_id, local_mean, official_mean, offset_value, error, trees, series \
                 FROM calibration WHERE lineage = ?1 AND evaluator_id = ?2 AND kind = 'offset' \
                 ORDER BY at DESC, id DESC LIMIT 1",
                params![lineage, evaluator_id],
                |r| {
                    Ok(CalRow {
                        lineage: r.get(0)?,
                        evaluator_id: r.get(1)?,
                        local_mean: r.get(2)?,
                        official_mean: r.get(3)?,
                        offset: r.get(4)?,
                        error: r.get(5)?,
                        trees_json: r.get(6)?,
                        series_json: r.get(7)?,
                    })
                },
            )
            .optional()?;

        let Some(CalRow {
            lineage: lin,
            evaluator_id: eval_id,
            local_mean,
            official_mean,
            offset,
            error,
            trees_json,
            series_json,
        }) = row
        else {
            return Ok(None);
        };

        let tree_ids: Vec<String> = serde_json::from_str(&trees_json).unwrap_or_default();
        let series_ids: Vec<String> = serde_json::from_str(&series_json).unwrap_or_default();
        let trees = tree_ids
            .into_iter()
            .enumerate()
            .map(|(i, tree_id)| hx_judge::CalibrationTreeSummary {
                tree_id,
                series_id: series_ids.get(i).cloned(),
                local_mean,
                official_mean,
                offset,
                official_runs: 2,
                local_jobs: 2,
                measurement_var: 0.0,
            })
            .collect();

        Ok(Some(hx_judge::CalibrationRecord {
            lineage: lin,
            evaluator_id: eval_id,
            local_mean,
            official_mean,
            offset,
            error,
            offset_sd: error,
            measurement_floor: error,
            trees,
        }))
    }

    /// Returns all recorded attestations from `state` (`attest:<provider>:<subject>`).
    pub fn list_attestations(&self) -> Result<Vec<(String, Value, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT key, value, since FROM state WHERE key LIKE 'attest:%' ORDER BY key ASC",
        )?;
        let mut out = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let raw: String = row.get(1)?;
            let since: String = row.get(2)?;
            let val: Value = serde_json::from_str(&raw)?;
            out.push((key, val, since));
        }
        Ok(out)
    }

    /// Returns the most recent base `(id, commit_hash, artifact, lineage)` if any exists.
    pub fn latest_base(&self) -> Result<Option<(String, String, String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, commit_hash, artifact, lineage FROM base ORDER BY since DESC, id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
    }

    /// Returns true if a series with `series_id` exists in the view.
    pub fn has_series(&self, series_id: &str) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM series WHERE id = ?1)",
            [series_id],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Returns true if a job with `job_id` exists in the view.
    pub fn has_job(&self, job_id: &str) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM job WHERE id = ?1)",
            [job_id],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Returns true if a trial `(job_id, idx)` exists in the view.
    pub fn has_trial(&self, job_id: &str, idx: u32) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM trial WHERE job = ?1 AND idx = ?2)",
            params![job_id, idx as i64],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Returns all `(artifact_hash, commit_hash)` pairs permanently marked `never_exact = 1`.
    pub fn never_exact_entries(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT hash, commit_hash FROM artifact WHERE never_exact = 1")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Checks consistency between `events.jsonl`, `view.sqlite` `meta`, and blobs on disk.
    /// Returns `Ok(true)` if consistent and intact, `Ok(false)` on any mismatch or torn line.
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

        // Verify all referenced 64-char SHA-256 blobs not explicitly dropped via `blob.dropped`.
        let mut dropped: BTreeSet<String> = BTreeSet::new();
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        for (ev, _) in &parsed.events {
            if ev.event_type == "blob.dropped" {
                if let Some(h) = ev.data.get("hash").and_then(Value::as_str) {
                    dropped.insert(h.to_string());
                }
            } else {
                collect_event_blob_hashes(ev, &mut referenced);
            }
        }
        for hash in referenced {
            if dropped.contains(&hash) {
                continue;
            }
            if read_blob_from_dir(&self.blobs_dir, &hash).is_err() {
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Reads a key from the `state` table and parses its JSON value.
    pub fn get_state(&self, key: &str) -> Result<Option<Value>> {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT value FROM state WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    /// Returns `true` if `commit_or_artifact` matches any artifact hash OR commit hash
    /// permanently marked `never_exact = 1` (e.g. built as `ceiling`, M0-T05).
    pub fn is_never_exact(&self, commit_or_artifact: &str) -> Result<bool> {
        is_never_exact_in_conn(&self.conn, commit_or_artifact)
    }

    /// Exports all verdicts sorted by `id` as canonical deterministic JSON
    /// (including `judge_lock`, `origin`, and M5 `rung`, `tripwire`, and separation marks).
    pub fn export_verdicts_canonical(&self) -> Result<String> {
        let mut stmt = self.conn.prepare(
            "SELECT id, series, outcome, mean, se, jobs_used, jobs, plan, \
             protocol_version, judge_lock, origin, rung, tripwire, \
             audit_author, author_overlap, single_family, mechanism_unknown, at \
             FROM verdict ORDER BY id ASC",
        )?;

        struct VerdictExportRow {
            id: String,
            series: String,
            outcome: String,
            mean: f64,
            se: f64,
            jobs_used: i64,
            jobs_str: String,
            plan_str: String,
            protocol_version: i64,
            judge_lock: String,
            origin: String,
            rung: Option<String>,
            tripwire: Option<String>,
            audit_author: bool,
            author_overlap: bool,
            single_family: bool,
            mechanism_unknown: bool,
            at: String,
        }

        let rows = stmt.query_map([], |row| {
            Ok(VerdictExportRow {
                id: row.get(0)?,
                series: row.get(1)?,
                outcome: row.get(2)?,
                mean: row.get(3)?,
                se: row.get(4)?,
                jobs_used: row.get(5)?,
                jobs_str: row.get(6)?,
                plan_str: row.get(7)?,
                protocol_version: row.get(8)?,
                judge_lock: row.get(9)?,
                origin: row.get(10)?,
                rung: row.get(11)?,
                tripwire: row.get(12)?,
                audit_author: row.get::<_, i64>(13)? != 0,
                author_overlap: row.get::<_, i64>(14)? != 0,
                single_family: row.get::<_, i64>(15)? != 0,
                mechanism_unknown: row.get::<_, i64>(16)? != 0,
                at: row.get(17)?,
            })
        })?;

        let mut list = Vec::new();
        for row in rows {
            let r = row?;
            let jobs_val: Value = serde_json::from_str(&r.jobs_str)?;
            let plan_val: Value = serde_json::from_str(&r.plan_str)?;
            list.push(json!({
                "id": r.id,
                "series": r.series,
                "outcome": r.outcome,
                "mean": r.mean,
                "se": r.se,
                "jobs_used": r.jobs_used,
                "jobs": jobs_val,
                "plan": plan_val,
                "protocol_version": r.protocol_version,
                "judge_lock": r.judge_lock,
                "origin": r.origin,
                "rung": r.rung,
                "tripwire": r.tripwire,
                "audit_author": r.audit_author,
                "author_overlap": r.author_overlap,
                "single_family": r.single_family,
                "mechanism_unknown": r.mechanism_unknown,
                "at": r.at,
            }));
        }

        to_canonical_json(&Value::Array(list))
    }

    /// Exports all 28 SQLite tables (17 M0–M4 + 8 M5 + 3 M6), each sorted by its primary key,
    /// as canonical JSON for full byte-for-byte rebuild verification (M0-T08, M5-T22, M6-T10).
    pub fn export_all_tables_canonical(&self) -> Result<String> {
        let tables: &[(&str, &str)] = &[
            ("action", "id"),
            ("anchor_set", "id"),
            ("artifact", "hash"),
            ("base", "id"),
            ("calibration", "id"),
            ("claim", "id"),
            ("debrief", "id"),
            ("exploit", "id"),
            ("goal", "id"),
            ("job", "id"),
            ("judge", "id"),
            ("leg", "id"),
            ("meta", "key"),
            ("observation", "id"),
            ("piece", "id"),
            ("plan", "id"),
            ("proposal", "id"),
            ("public_item", "id"),
            ("question", "id"),
            ("quota_sample", "seq"),
            ("rating", "set_id, pair, seq"),
            ("release", "id"),
            ("request", "leg, id"),
            ("series", "id"),
            ("state", "key"),
            ("strategist_run", "id"),
            ("trial", "id"),
            ("verdict", "id"),
        ];

        let mut root = serde_json::Map::new();
        for &(table, order_col) in tables {
            let sql = format!("SELECT * FROM {table} ORDER BY {order_col} ASC");
            let mut stmt = self.conn.prepare(&sql)?;
            let col_names: Vec<String> = stmt
                .column_names()
                .into_iter()
                .map(|s| s.to_string())
                .collect();

            let mut table_rows = Vec::new();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let mut obj = serde_json::Map::new();
                for (i, col_name) in col_names.iter().enumerate() {
                    let val = sqlite_value_to_json(row.get_ref(i)?);
                    obj.insert(col_name.clone(), val);
                }
                table_rows.push(Value::Object(obj));
            }
            root.insert(table.to_string(), Value::Array(table_rows));
        }

        to_canonical_json(&Value::Object(root))
    }

    /// Returns all event records currently in `events.jsonl` in `seq` order.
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
            validate_event_rules(&self.conn, &ev.event_type, &ev.by, &ev.data)?;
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

    fn seed_id_counters(&self, events: &[(EventRecord, String)]) {
        let mut counters = self.id_counters.borrow_mut();
        counters.clear();
        for (ev, _) in events {
            record_id_from_event(&mut counters, ev);
        }
    }

    fn observe_event_ids(&self, ev: &EventRecord) {
        let mut counters = self.id_counters.borrow_mut();
        record_id_from_event(&mut counters, ev);
    }
}

fn parse_judge_role(role: &str) -> Option<hx_judge::ArmRole> {
    match role {
        "base" => Some(hx_judge::ArmRole::Base),
        "copy" => Some(hx_judge::ArmRole::Copy),
        "candidate" => Some(hx_judge::ArmRole::Candidate),
        "ceiling" => Some(hx_judge::ArmRole::Ceiling),
        "trace" => Some(hx_judge::ArmRole::Trace),
        "panel" => Some(hx_judge::ArmRole::Panel),
        "half_a" => Some(hx_judge::ArmRole::HalfA),
        "half_b" => Some(hx_judge::ArmRole::HalfB),
        _ => None,
    }
}

fn parse_judge_job_state(state: &str) -> hx_judge::JobState {
    match state {
        "queued" => hx_judge::JobState::Queued,
        "building" => hx_judge::JobState::Building,
        "checking" => hx_judge::JobState::Checking,
        "ready" => hx_judge::JobState::Ready,
        "running" => hx_judge::JobState::Running,
        "done" => hx_judge::JobState::Done,
        "refused" => hx_judge::JobState::Refused,
        "void" => hx_judge::JobState::Void,
        _ => hx_judge::JobState::Interrupted,
    }
}

fn record_id_from_event(counters: &mut HashMap<String, u64>, ev: &EventRecord) {
    for field in ["id", "rule_id"] {
        if let Some(id) = ev.data.get(field).and_then(Value::as_str) {
            if let Some((prefix, num)) = split_prefixed_id(id) {
                let entry = counters.entry(prefix.to_string()).or_insert(0);
                if num > *entry {
                    *entry = num;
                }
            }
        }
    }
}

fn split_prefixed_id(id: &str) -> Option<(&str, u64)> {
    let split_pos = id.find(|c: char| c.is_ascii_digit())?;
    if split_pos == 0 {
        return None;
    }
    let prefix = &id[..split_pos];
    let rest = &id[split_pos..];
    if !prefix.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let num: u64 = rest.parse().ok()?;
    Some((prefix, num))
}

fn now_utc_iso8601_ms() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn validate_writer(by: &str) -> Result<()> {
    if !ALLOWED_WRITERS.contains(&by) {
        return Err(HxCoreError::InvalidEvent {
            event_type: "*".to_string(),
            message: format!("unknown writer '{by}'"),
        });
    }
    Ok(())
}

fn validate_event_type(event_type: &str) -> Result<()> {
    if !KNOWN_EVENT_TYPES.contains(&event_type) {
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
            ts: now_utc_iso8601_ms(),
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
        if !ALLOWED_WRITERS.contains(&record.by.as_str()) {
            return Err(HxCoreError::Corruption {
                line: line_no,
                message: format!("unknown writer '{}'", record.by),
            });
        }
        if !KNOWN_EVENT_TYPES.contains(&record.event_type.as_str()) {
            return Err(HxCoreError::Corruption {
                line: line_no,
                message: format!("unknown event type '{}'", record.event_type),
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

    // Ensure pre-M7 SQLite views rebuild seamlessly so `proposal.action` accepts `'route'` (D67).
    let proposal_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'proposal'",
            [],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    if !proposal_sql.is_some_and(|s| s.contains("'route'")) {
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

fn is_never_exact_in_conn(conn: &Connection, commit_or_artifact: &str) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(\
            SELECT 1 FROM artifact WHERE (hash = ?1 OR commit_hash = ?1) AND never_exact = 1 \
            UNION \
            SELECT 1 FROM exploit WHERE commit_hash = ?1\
         )",
        [commit_or_artifact],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

/// Look up the judge kind associated with `lock_hash` (`judge` table first, falling back to
/// `state['pack']`, and defaulting to `"program"` for M0–M4 ledgers).
fn lookup_judge_kind_for_lock(conn: &Connection, lock_hash: &str) -> Result<String> {
    let from_judge: Option<String> = conn
        .query_row(
            "SELECT kind FROM judge WHERE lock_hash = ?1 ORDER BY version DESC LIMIT 1",
            [lock_hash],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(k) = from_judge {
        return Ok(k);
    }
    let from_pack: Option<String> = conn
        .query_row("SELECT value FROM state WHERE key = 'pack'", [], |r| {
            r.get(0)
        })
        .optional()?;
    if let Some(raw) = from_pack {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(k) = val.get("judge_kind").and_then(Value::as_str) {
                return Ok(k.to_string());
            }
        }
    }
    Ok("program".to_string())
}

/// The optional `goal` of `series.opened` and `verdict.recorded`: a goal of this ledger.
fn check_goal_field<'a>(
    conn: &Connection,
    event_type: &str,
    data: &'a Value,
) -> Result<Option<&'a str>> {
    if data.get("goal").is_none_or(Value::is_null) {
        return Ok(None);
    }
    let goal = req_str(data, "goal", event_type)?;
    let known: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal WHERE id = ?1)",
        [goal],
        |r| r.get(0),
    )?;
    if known == 0 {
        return Err(HxCoreError::Epistemic(format!(
            "no_charter: {event_type} names unknown goal '{goal}'"
        )));
    }
    Ok(Some(goal))
}

/// Enforces epistemic rules, D57/M5 constraints, and required event fields in Rust.
fn validate_event_rules(conn: &Connection, event_type: &str, by: &str, data: &Value) -> Result<()> {
    match event_type {
        "pack.loaded" => {
            let kind = req_str(data, "judge_kind", event_type)?;
            if !matches!(kind, "program" | "pairwise" | "blocks") {
                return Err(HxCoreError::Epistemic(format!(
                    "pack.loaded judge_kind '{kind}' refused: expected 'program', 'pairwise', or 'blocks'"
                )));
            }
            let lock = req_str(data, "judge_lock", event_type)?;
            if lock.trim().is_empty() {
                return Err(HxCoreError::Epistemic(
                    "pack.loaded requires non-empty judge_lock (D57)".to_string(),
                ));
            }
        }
        "charter.recorded" => {
            if by != "owner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'owner' may record a charter, got by='{by}' (D42)"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let _charter = req_str(data, "charter", event_type)?;
            let state = req_str(data, "state", event_type)?;
            if !matches!(state, "draft" | "active" | "done" | "ended" | "stopped") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid charter state '{state}'"
                )));
            }
            if let Some(cls) = opt_str(data, "class") {
                crate::privacy::PrivacyClass::parse(cls)?;
            }
        }
        "charter.changed" => {
            if by != "owner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'owner' may change a charter, got by='{by}' (D42)"
                )));
            }
            let id = req_str(data, "id", event_type)?;
            let has_any = data.get("state").is_some()
                || data.get("done_rule").is_some()
                || data.get("charter").is_some()
                || data.get("class").is_some()
                || data.get("horizon").is_some()
                || data.get("reason").is_some();
            if !has_any {
                return Err(HxCoreError::InvalidEvent {
                    event_type: event_type.to_string(),
                    message: "charter.changed requires at least one optional field".to_string(),
                });
            }
            let cur_state_s: Option<String> = conn
                .query_row("SELECT state FROM goal WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            let Some(cur_state_s) = cur_state_s else {
                return Err(HxCoreError::Epistemic(format!(
                    "no_charter: charter.changed references unknown goal '{id}'"
                )));
            };
            let cur_state = crate::charter::CharterState::parse(&cur_state_s)?;
            if matches!(
                cur_state,
                crate::charter::CharterState::Done
                    | crate::charter::CharterState::Ended
                    | crate::charter::CharterState::Stopped
            ) {
                return Err(HxCoreError::Epistemic(format!(
                    "cannot change goal '{id}' in terminal state '{}'",
                    cur_state.as_str()
                )));
            }
            if let Some(state) = opt_str(data, "state") {
                if !matches!(state, "active" | "done" | "ended" | "stopped") {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid charter.changed state '{state}'"
                    )));
                }
                let next_state = crate::charter::CharterState::parse(state)?;
                if next_state != cur_state && !cur_state.can_transition_to(next_state) {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid charter transition for goal '{id}': '{}' -> '{}'",
                        cur_state.as_str(),
                        next_state.as_str()
                    )));
                }
            }
            if let Some(cls) = opt_str(data, "class") {
                crate::privacy::PrivacyClass::parse(cls)?;
            }
        }
        "plan.recorded" => {
            if !matches!(by, "runner" | "owner") {
                return Err(HxCoreError::Epistemic(format!(
                    "plan.recorded must be written by 'runner' or 'owner', got by='{by}'"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let _goal = req_str(data, "goal", event_type)?;
            let kind = req_str(data, "kind", event_type)?;
            if !matches!(kind, "program" | "pairwise" | "blocks") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid plan kind '{kind}'"
                )));
            }
            let _plan = req_str(data, "plan", event_type)?;
            let _valid = req_bool(data, "valid", event_type)?;
        }
        "judge.changed" => {
            let id = req_str(data, "id", event_type)?;
            let _goal = req_str(data, "goal", event_type)?;
            let state = req_str(data, "state", event_type)?;
            match state {
                "proposed" | "locked" | "superseded" => {
                    if by != "owner" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'owner' may transition judge '{id}' to '{state}', got by='{by}' (D47)"
                        )));
                    }
                }
                "building" => {
                    if by != "runner" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'runner' may transition judge '{id}' to 'building', got by='{by}'"
                        )));
                    }
                }
                "tested" => {
                    if by != "bench" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'bench' may transition judge '{id}' to 'tested', got by='{by}'"
                        )));
                    }
                }
                "rejected" => {
                    if !matches!(by, "owner" | "runner") {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'owner' or 'runner' may reject judge '{id}', got by='{by}'"
                        )));
                    }
                }
                other => {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid judge state '{other}'"
                    )));
                }
            }
            if let Some(kind) = opt_str(data, "kind") {
                if !matches!(kind, "program" | "pairwise" | "blocks") {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid judge kind '{kind}'"
                    )));
                }
            }
            let next_judge_state = crate::judge_plan::JudgeState::parse(state)?;
            let cur_judge_state_opt: Option<String> = conn
                .query_row("SELECT state FROM judge WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            if let Some(cur_s) = cur_judge_state_opt {
                let cur_judge_state = crate::judge_plan::JudgeState::parse(&cur_s)?;
                if next_judge_state != cur_judge_state
                    && !cur_judge_state.can_transition_to(next_judge_state)
                {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid judge transition for '{id}': '{}' -> '{}'",
                        cur_judge_state.as_str(),
                        next_judge_state.as_str()
                    )));
                }
            } else if next_judge_state == crate::judge_plan::JudgeState::Superseded {
                return Err(HxCoreError::Epistemic(format!(
                    "cannot supersede nonexistent judge '{id}'"
                )));
            }
            if state == "locked" {
                let lock_hash = opt_nonempty_str(data, "lock_hash");
                if lock_hash.is_none() {
                    return Err(HxCoreError::Epistemic(format!(
                        "locking judge '{id}' requires non-empty lock_hash (D47)"
                    )));
                }
                let has_open_exploit: i64 = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM exploit WHERE judge = ?1 AND state = 'open')",
                    [id],
                    |r| r.get(0),
                )?;
                if has_open_exploit != 0 {
                    return Err(HxCoreError::Epistemic(format!(
                        "cannot lock judge '{id}': at least one exploit is still 'open' (D46)"
                    )));
                }
            }
        }
        "judge.tested" => {
            if by != "bench" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'bench' may write judge.tested, got by='{by}'"
                )));
            }
            let _judge = req_str(data, "judge", event_type)?;
            let _report = req_str(data, "report", event_type)?;
            if data.get("failed").and_then(Value::as_array).is_none() {
                return Err(HxCoreError::InvalidEvent {
                    event_type: event_type.to_string(),
                    message: "judge.tested requires array field 'failed'".to_string(),
                });
            }
        }
        "exploit.changed" => {
            let _id = req_str(data, "id", event_type)?;
            let _judge = req_str(data, "judge", event_type)?;
            let state = req_str(data, "state", event_type)?;
            match state {
                "open" | "guarded" => {
                    if by != "bench" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'bench' may write exploit state '{state}', got by='{by}'"
                        )));
                    }
                }
                "declared" => {
                    if by != "owner" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'owner' may declare an exploit, got by='{by}'"
                        )));
                    }
                }
                other => {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid exploit state '{other}'"
                    )));
                }
            }
        }
        "anchors.recorded" => {
            if by != "bench" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'bench' may write anchors.recorded, got by='{by}'"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let _goal = req_str(data, "goal", event_type)?;
            let _hash = req_str(data, "hash", event_type)?;
        }
        "rating.recorded" => {
            if by != "owner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'owner' may write rating.recorded (origin 'owner'), got by='{by}' (D50)"
                )));
            }
            let _set = req_str(data, "set", event_type)?;
            let _pair = req_str(data, "pair", event_type)?;
            let choice = req_str(data, "choice", event_type)?;
            if !matches!(choice, "a" | "b" | "tie") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid rating choice '{choice}'"
                )));
            }
            let use_kind = req_str(data, "use", event_type)?;
            if !matches!(
                use_kind,
                "test" | "fit" | "retest" | "audit" | "fresh" | "promotion"
            ) {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid rating use '{use_kind}'"
                )));
            }
        }
        "action.changed" => {
            if by != "release" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'release' may write action.changed, got by='{by}' (D54)"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let state = req_str(data, "state", event_type)?;
            if !matches!(
                state,
                "staged" | "approved" | "sent" | "handed" | "done" | "refused" | "unknown"
            ) {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid action state '{state}'"
                )));
            }
            let mode = req_str(data, "mode", event_type)?;
            if !matches!(mode, "manual" | "interface") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid action mode '{mode}'"
                )));
            }
            let _type = req_str(data, "type", event_type)?;
            let _payload = req_str(data, "payload", event_type)?;
        }
        "observation.recorded" => {
            if by != "watcher" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'watcher' may write observation.recorded (origin 'observed'), got by='{by}' (D50)"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let _metric = req_str(data, "metric", event_type)?;
            let _value = req_f64(data, "value", event_type)?;
            let source = req_str(data, "source", event_type)?;
            if !matches!(source, "interface" | "import") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid observation source '{source}'"
                )));
            }
        }
        "series.opened" => {
            check_goal_field(conn, event_type, data)?;
            let lock = req_str(data, "judge_lock", event_type)?;
            if lock.trim().is_empty() {
                return Err(HxCoreError::Epistemic(
                    "series.opened requires non-empty judge_lock (D57)".to_string(),
                ));
            }
            let use_kind = req_str(data, "use", event_type)?;
            let artifact = req_str(data, "artifact", event_type)?;
            if matches!(use_kind, "candidate" | "stack") {
                if is_never_exact_in_conn(conn, artifact)? {
                    return Err(HxCoreError::Epistemic(format!(
                        "marked_ceiling: artifact '{artifact}' is permanently marked non-exact"
                    )));
                }
                let commit_opt: Option<String> = conn
                    .query_row(
                        "SELECT commit_hash FROM artifact WHERE hash = ?1",
                        [artifact],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(commit) = commit_opt {
                    if is_never_exact_in_conn(conn, &commit)? {
                        return Err(HxCoreError::Epistemic(format!(
                            "marked_ceiling: commit '{commit}' is permanently marked non-exact"
                        )));
                    }
                }
            }
        }
        "verdict.recorded" => {
            if by != "bench" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'bench' may record verdicts, got '{by}'"
                )));
            }
            let origin = req_str(data, "origin", event_type)?;
            if !matches!(origin, "measured" | "graded" | "observed" | "owner") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid verdict origin '{origin}'"
                )));
            }
            let lock = req_str(data, "judge_lock", event_type)?;
            if lock.trim().is_empty() {
                return Err(HxCoreError::Epistemic(
                    "verdict.recorded requires non-empty judge_lock (D57)".to_string(),
                ));
            }
            if let Some(rung) = opt_str(data, "rung") {
                if !matches!(rung, "outcome" | "leading" | "local") {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid verdict rung '{rung}'"
                    )));
                }
            }
            let series_id = req_str(data, "series", event_type)?;
            if let Some(goal) = check_goal_field(conn, event_type, data)? {
                let series_goal = crate::charter::goal_for_series(conn, series_id)?;
                if let Some(s_goal) = series_goal.filter(|s_goal| s_goal != goal) {
                    return Err(HxCoreError::Epistemic(format!(
                        "verdict goal '{goal}' refused: series '{series_id}' is for goal '{s_goal}'"
                    )));
                }
            }
            let series_lock: Option<String> = conn
                .query_row(
                    "SELECT judge_lock FROM series WHERE id = ?1",
                    [series_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(s_lock) = series_lock {
                if s_lock != lock {
                    return Err(HxCoreError::Epistemic(format!(
                        "verdict judge_lock '{lock}' does not match series '{series_id}' judge_lock '{s_lock}'"
                    )));
                }
            }

            // D50 / Spec 11 §8 / M5-T14: derive allowed origin from the judge's lock.
            let judge_kind = lookup_judge_kind_for_lock(conn, lock)?;
            let graded_stage = data
                .get("graded_stage")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let origin_valid = if graded_stage {
                origin == "graded"
            } else {
                match judge_kind.as_str() {
                    "program" => origin == "measured",
                    "pairwise" => matches!(origin, "graded" | "owner"),
                    "blocks" => origin == "observed",
                    _ => false,
                }
            };
            if !origin_valid {
                return Err(HxCoreError::Epistemic(format!(
                    "verdict origin '{origin}' refused for judge kind '{judge_kind}' (graded_stage={graded_stage}) (D50)"
                )));
            }
        }
        "base.changed" => {
            let artifact = req_str(data, "artifact", event_type)?;
            let commit = req_str(data, "commit", event_type)?;
            if is_never_exact_in_conn(conn, artifact)? || is_never_exact_in_conn(conn, commit)? {
                return Err(HxCoreError::Epistemic(
                    "marked_ceiling: cannot promote non-exact commit or artifact to base"
                        .to_string(),
                ));
            }
        }
        "release.changed" => {
            let tree = req_str(data, "tree", event_type)?;
            if is_never_exact_in_conn(conn, tree)? {
                return Err(HxCoreError::Epistemic(format!(
                    "marked_ceiling: cannot release non-exact commit or artifact '{tree}'"
                )));
            }
        }
        "class.lowered" => {
            if !matches!(by, "owner" | "release") {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'owner' or 'release' may lower a class, got by='{by}'"
                )));
            }
            let record = req_str(data, "record", event_type)?;
            let from = req_str(data, "from", event_type)?;
            let to = req_str(data, "to", event_type)?;
            if opt_nonempty_str(data, "reason").is_none() {
                return Err(HxCoreError::Epistemic(
                    "class.lowered requires a non-empty 'reason'".to_string(),
                ));
            }
            let from_cls = crate::privacy::PrivacyClass::parse(from)?;
            let to_cls = crate::privacy::PrivacyClass::parse(to)?;
            if to_cls >= from_cls {
                return Err(HxCoreError::Epistemic(format!(
                    "class.lowered requires to ('{to}') < from ('{from}')"
                )));
            }
            // D35: a measured claim cannot be lowered to open.
            if to_cls == crate::privacy::PrivacyClass::Open {
                let claim_origin: Option<String> = conn
                    .query_row("SELECT origin FROM claim WHERE id = ?1", [record], |r| {
                        r.get(0)
                    })
                    .optional()?;
                if claim_origin.as_deref() == Some("measured") {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: D35 refuses lowering measured claim '{record}' to 'open'"
                    )));
                }
            }
        }
        "class.changed" => {
            let record = req_str(data, "record", event_type)?;
            let from = req_str(data, "from", event_type)?;
            let to = req_str(data, "to", event_type)?;
            let from_cls = crate::privacy::PrivacyClass::parse(from)?;
            let to_cls = crate::privacy::PrivacyClass::parse(to)?;
            let new_sealed_to = opt_nonempty_str(data, "sealed_to");
            if to_cls == crate::privacy::PrivacyClass::Sealed && new_sealed_to.is_none() {
                return Err(HxCoreError::Epistemic(
                    "class.changed to 'sealed' requires non-empty 'sealed_to'".to_string(),
                ));
            }
            let resealing_family = from_cls == crate::privacy::PrivacyClass::Sealed
                && to_cls == crate::privacy::PrivacyClass::Sealed
                && {
                    let cur_sealed: Option<String> = conn
                        .query_row(
                            "SELECT sealed_to FROM question WHERE id = ?1 \
                             UNION ALL SELECT sealed_to FROM claim WHERE id = ?1 \
                             UNION ALL SELECT sealed_to FROM piece WHERE id = ?1 \
                             LIMIT 1",
                            [record],
                            |r| r.get(0),
                        )
                        .optional()?
                        .flatten();
                    cur_sealed.as_deref() != new_sealed_to
                };
            if to_cls < from_cls || resealing_family {
                if !matches!(by, "owner" | "release") {
                    return Err(HxCoreError::Epistemic(format!(
                        "only 'owner' or 'release' may lower or re-seal a class, got by='{by}'"
                    )));
                }
                if opt_nonempty_str(data, "reason").is_none() {
                    return Err(HxCoreError::Epistemic(
                        "lowering or re-sealing a class requires a non-empty 'reason'".to_string(),
                    ));
                }
            }
            if to_cls < from_cls && to_cls == crate::privacy::PrivacyClass::Open {
                let claim_origin: Option<String> = conn
                    .query_row("SELECT origin FROM claim WHERE id = ?1", [record], |r| {
                        r.get(0)
                    })
                    .optional()?;
                if claim_origin.as_deref() == Some("measured") {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: D35 refuses lowering measured claim '{record}' to 'open'"
                    )));
                }
            }
        }
        "question.created" => {
            let class = req_str(data, "class", event_type)?;
            let cls = crate::privacy::PrivacyClass::parse(class)?;
            if cls == crate::privacy::PrivacyClass::Sealed
                && opt_nonempty_str(data, "sealed_to").is_none()
            {
                return Err(HxCoreError::Epistemic(
                    "sealed question requires non-empty 'sealed_to'".to_string(),
                ));
            }
            let origin = req_str(data, "origin", event_type)?;
            if origin.trim().is_empty() {
                return Err(HxCoreError::Epistemic(
                    "question.created requires non-empty 'origin'".to_string(),
                ));
            }
            let unsteered = data
                .get("unsteered")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if origin == "strategist" && unsteered {
                return Err(HxCoreError::Epistemic(
                    "unsteered_lane: strategist cannot create a question on the unsteered lane (D62)"
                        .to_string(),
                ));
            }
        }
        "strategist.woke" => {
            if by != "runner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'runner' may write strategist.woke, got by='{by}' (D59)"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let goal = req_str(data, "goal", event_type)?;
            let trigger = req_str(data, "trigger", event_type)?;
            if !matches!(trigger, "talk" | "digest" | "event") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid strategist trigger '{trigger}': expected 'talk', 'digest', or 'event'"
                )));
            }
            let _provider = req_str(data, "provider", event_type)?;
            let _model = req_str(data, "model", event_type)?;
            let _tool_version = req_str(data, "tool_version", event_type)?;
            let goal_exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM goal WHERE id = ?1)",
                [goal],
                |r| r.get(0),
            )?;
            if goal_exists == 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "no_charter: strategist.woke references unknown goal '{goal}' (D59)"
                )));
            }
        }
        "strategist.noted" => {
            if by != "runner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'runner' may write strategist.noted, got by='{by}' (D60)"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let _goal = req_str(data, "goal", event_type)?;
            let run = req_str(data, "run", event_type)?;
            let _notebook = req_str(data, "notebook", event_type)?;
            let _valid = req_bool(data, "valid", event_type)?;
            let run_exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM strategist_run WHERE id = ?1)",
                [run],
                |r| r.get(0),
            )?;
            if run_exists == 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "strategist.noted references unknown strategist_run '{run}'"
                )));
            }
        }
        "proposal.changed" => {
            let id = req_str(data, "id", event_type)?;
            let goal = req_str(data, "goal", event_type)?;
            let action = req_str(data, "action", event_type)?;
            if !matches!(action, "ask" | "pin" | "drop" | "reopen" | "route") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid proposal action '{action}': expected 'ask', 'pin', 'drop', 'reopen', or 'route'"
                )));
            }
            let state = req_str(data, "state", event_type)?;
            match state {
                "accepted" | "rejected" => {
                    if by != "owner" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'owner' may set proposal '{id}' state to '{state}', got by='{by}' (D61)"
                        )));
                    }
                }
                "staged" | "expired" | "refused" => {
                    if by != "runner" {
                        return Err(HxCoreError::Epistemic(format!(
                            "only 'runner' may set proposal '{id}' state to '{state}', got by='{by}' (D61)"
                        )));
                    }
                }
                other => {
                    return Err(HxCoreError::Epistemic(format!(
                        "invalid proposal state '{other}'"
                    )));
                }
            }
            let payload = data
                .get("payload")
                .ok_or_else(|| HxCoreError::InvalidEvent {
                    event_type: event_type.to_string(),
                    message: "proposal.changed requires field 'payload'".to_string(),
                })?;
            if matches!(state, "staged" | "accepted") {
                if let Some(obj) = payload.as_object() {
                    let has_method = obj
                        .get("method")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    let has_instructions = obj
                        .get("instructions")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    if has_method || has_instructions {
                        return Err(HxCoreError::Epistemic(
                            "method_prose_forbidden: strategist proposal payload must not include 'method' or 'instructions' (D61)"
                                .to_string(),
                        ));
                    }
                }
            }
            let goal_exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM goal WHERE id = ?1)",
                [goal],
                |r| r.get(0),
            )?;
            if goal_exists == 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "no_charter: proposal.changed references unknown goal '{goal}'"
                )));
            }
        }
        "debrief.recorded" => {
            if by != "runner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'runner' may write debrief.recorded, got by='{by}' (D63)"
                )));
            }
            let _id = req_str(data, "id", event_type)?;
            let leg_id = req_str(data, "leg", event_type)?;
            let mode = req_str(data, "mode", event_type)?;
            if !matches!(mode, "resume" | "fallback") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid debrief mode '{mode}': expected 'resume' or 'fallback'"
                )));
            }
            let _provider = req_str(data, "provider", event_type)?;
            let _transcript = req_str(data, "transcript", event_type)?;
            let leg_state: Option<String> = conn
                .query_row("SELECT state FROM leg WHERE id = ?1", [leg_id], |r| {
                    r.get(0)
                })
                .optional()?;
            match leg_state.as_deref() {
                None => {
                    return Err(HxCoreError::Epistemic(format!(
                        "debrief.recorded references unknown leg '{leg_id}'"
                    )));
                }
                Some("running" | "starting") => {
                    return Err(HxCoreError::Epistemic(format!(
                        "leg_running: cannot debrief leg '{leg_id}' while in state '{}' (D63)",
                        leg_state.as_deref().unwrap_or("")
                    )));
                }
                Some(_) => {}
            }
        }
        "piece.changed" => {
            if let Some(class) = opt_nonempty_str(data, "class") {
                let cls = crate::privacy::PrivacyClass::parse(class)?;
                if cls == crate::privacy::PrivacyClass::Sealed
                    && opt_nonempty_str(data, "sealed_to").is_none()
                {
                    return Err(HxCoreError::Epistemic(
                        "sealed piece requires non-empty 'sealed_to'".to_string(),
                    ));
                }
            }
        }
        "leg.started" => {
            let purpose = opt_str(data, "purpose").unwrap_or("work");
            if !matches!(purpose, "work" | "grade") {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid leg purpose '{purpose}'"
                )));
            }
            if purpose == "work" && opt_nonempty_str(data, "question").is_none() {
                return Err(HxCoreError::InvalidEvent {
                    event_type: event_type.to_string(),
                    message: "leg.started with purpose 'work' requires 'question'".to_string(),
                });
            }
        }
        "claim.added" => {
            let kind = req_str(data, "kind", event_type)?;
            let origin = req_str(data, "origin", event_type)?;
            let class = req_str(data, "class", event_type)?;

            if !matches!(
                origin,
                "measured" | "derived" | "read" | "guessed" | "observed" | "graded" | "owner"
            ) {
                return Err(HxCoreError::Epistemic(format!(
                    "invalid claim origin '{origin}'"
                )));
            }
            if origin == "measured" && by != "bench" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'bench' may write origin='measured' claims, got by='{by}' (D8)"
                )));
            }
            if origin == "graded" && by != "bench" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'bench' may write origin='graded' claims, got by='{by}' (D50)"
                )));
            }
            if origin == "observed" && by != "watcher" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'watcher' may write origin='observed' claims, got by='{by}' (D50)"
                )));
            }
            if origin == "owner" && by != "owner" {
                return Err(HxCoreError::Epistemic(format!(
                    "only 'owner' may write origin='owner' claims, got by='{by}' (D50)"
                )));
            }
            // D64 / Spec 12 §8.2: strategist notes can only ever have origin `derived` or `guessed`.
            let from_strategist = opt_str(data, "source") == Some("strategist")
                || opt_str(data, "leg").is_some_and(|s| s.starts_with("sr"));
            if from_strategist && !matches!(origin, "derived" | "guessed") {
                return Err(HxCoreError::Epistemic(format!(
                    "origin: strategist cannot write claim with origin '{origin}' (only 'derived' or 'guessed' allowed, D64)"
                )));
            }
            if origin == "measured" && class == "open" {
                return Err(HxCoreError::Epistemic(
                    "class: D35 every measurement we make is at least 'private', never 'open'"
                        .to_string(),
                ));
            }
            if class == "sealed" && opt_nonempty_str(data, "sealed_to").is_none() {
                return Err(HxCoreError::Epistemic(
                    "sealed claim requires sealed_to".to_string(),
                ));
            }
            if kind == "issue" {
                let judge = opt_nonempty_str(data, "judge");
                let stage = opt_nonempty_str(data, "stage");
                let direction = opt_nonempty_str(data, "direction");
                if judge.is_none()
                    || stage.is_none()
                    || !matches!(direction, Some("over" | "under"))
                {
                    return Err(HxCoreError::Epistemic(
                        "issue claim requires non-empty judge, stage, and direction ('over' or 'under') (D49)"
                            .to_string(),
                    ));
                }
            }
            if kind == "price"
                && (opt_nonempty_str(data, "removed").is_none()
                    || data.get("value").and_then(Value::as_f64).is_none())
            {
                return Err(HxCoreError::Epistemic(
                    "price claim requires 'removed' and numeric 'value'".to_string(),
                ));
            }
            if kind == "closure" {
                let form = opt_nonempty_str(data, "form");
                let base = opt_nonempty_str(data, "base");
                let scope = opt_nonempty_str(data, "scope");
                let killed_by = opt_nonempty_str(data, "reason")
                    .or_else(|| opt_nonempty_str(data, "killed_by"));

                if form.is_none() || base.is_none() || scope.is_none() || killed_by.is_none() {
                    return Err(HxCoreError::Epistemic(
                        "closure_incomplete: closure requires non-empty form, base, reason/killed_by, and scope (D9)"
                            .to_string(),
                    ));
                }

                // D9 & D50: verdict must be 'level' or 'worse', AND origin must be 'measured' or 'owner'
                // ('graded' and 'observed' verdicts close nothing — Spec 11 §8, M5-T14).
                match opt_nonempty_str(data, "verdict") {
                    Some(verdict_id) => {
                        let row: Option<(String, String)> = conn
                            .query_row(
                                "SELECT outcome, origin FROM verdict WHERE id = ?1",
                                [verdict_id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        match row {
                            Some((outcome, v_origin)) => {
                                if !matches!(outcome.as_str(), "level" | "worse") {
                                    return Err(HxCoreError::Epistemic(format!(
                                        "closure refused: verdict '{verdict_id}' has outcome '{outcome}', only 'level' or 'worse' may close (D9)"
                                    )));
                                }
                                if !matches!(v_origin.as_str(), "measured" | "owner") {
                                    return Err(HxCoreError::Epistemic(format!(
                                        "closure refused: verdict '{verdict_id}' has origin '{v_origin}'; graded and observed verdicts support no closure (D50)"
                                    )));
                                }
                            }
                            None => {
                                return Err(HxCoreError::Epistemic(format!(
                                    "closure refused: verdict '{verdict_id}' not found (D9)"
                                )));
                            }
                        }
                    }
                    None => {
                        // Allow imported closures (`origin == "read"` with non-empty `source_line`,
                        // M1-12) since historical notes predate the ledger and carry origin `read`
                        // (never `measured`), while still enforcing `form`, `base`, `reason`, `scope`.
                        let is_imported_read =
                            origin == "read" && opt_nonempty_str(data, "source_line").is_some();
                        if !is_imported_read {
                            // Allow a closure without verdict only if killed_by cites an existing measured or owner claim.
                            let reason_id = killed_by.unwrap();
                            let measured_claim_exists: i64 = conn.query_row(
                                "SELECT EXISTS(SELECT 1 FROM claim WHERE id = ?1 AND origin IN ('measured','owner'))",
                                [reason_id],
                                |r| r.get(0),
                            )?;
                            if measured_claim_exists == 0 {
                                return Err(HxCoreError::Epistemic(
                                    "closure refused: requires a 'level' or 'worse' verdict (or a measured/owner claim id as reason) (D9, D50)"
                                        .to_string(),
                                ));
                            }
                        }
                    }
                }
            }
        }
        "claim.changed" if data.get("origin").is_some() => {
            return Err(HxCoreError::Epistemic(
                "claim origin cannot be changed or upgraded (D8)".to_string(),
            ));
        }
        "message.said" | "task.changed" | "version.kept" | "session.changed" | "instrument.set"
        | "call.changed" | "keeper.woken" => {
            crate::keeper::validate_keeper_event(event_type, by, data)?;
        }
        _ => {}
    }

    Ok(())
}

/// Pure projection of one `EventRecord` into the SQLite view inside an active transaction.
fn apply_event(conn: &Connection, ev: &EventRecord) -> Result<()> {
    let d = &ev.data;
    let t = ev.event_type.as_str();
    let ts = ev.ts.as_str();

    match t {
        "ledger.opened" => {
            upsert_state(conn, "ledger", d, ts)?;
        }
        "ledger.repaired" => {
            upsert_state(conn, "ledger:last_repair", d, ts)?;
        }
        "supervisor.started" | "supervisor.stopped" => {
            let mut val = d.clone();
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "state".to_string(),
                    Value::String(if t == "supervisor.started" {
                        "running".to_string()
                    } else {
                        "stopped".to_string()
                    }),
                );
            }
            upsert_state(conn, "supervisor", &val, ts)?;
        }
        "pack.loaded" => {
            upsert_state(conn, "pack", d, ts)?;
        }
        "control.changed" => {
            let control = req_str(d, "control", t)?;
            let key = match opt_nonempty_str(d, "provider") {
                Some(prov) => format!("{control}:{prov}"),
                None => control.to_string(),
            };
            upsert_state(conn, &key, d, ts)?;
        }
        "attest.recorded" => {
            let provider = req_str(d, "provider", t)?;
            let subject = req_str(d, "subject", t)?;
            upsert_state(conn, &format!("attest:{provider}:{subject}"), d, ts)?;
        }
        "doctor.recorded" => {
            let item = req_str(d, "item", t)?;
            let tool = req_str(d, "tool", t)?;
            upsert_state(conn, &format!("doctor:{item}:{tool}"), d, ts)?;
        }
        "freeze.changed" => {
            if let Some(eval_id) = opt_str(d, "evaluator_id") {
                upsert_state(conn, &format!("freeze:{eval_id}"), d, ts)?;
            } else if let Some(judge_id) = opt_str(d, "judge") {
                upsert_state(conn, &format!("freeze:judge:{judge_id}"), d, ts)?;
            } else {
                return Err(HxCoreError::InvalidEvent {
                    event_type: t.to_string(),
                    message: "freeze.changed requires 'evaluator_id' or 'judge'".to_string(),
                });
            }
        }
        "bar.read" => {
            upsert_state(conn, "bar", d, ts)?;
        }
        "provider.changed" => {
            let provider = req_str(d, "provider", t)?;
            upsert_state(conn, &format!("provider:{provider}"), d, ts)?;
        }
        "class.lowered" => {
            let record_id = req_str(d, "record", t)?;
            let to_class = req_str(d, "to", t)?;
            let cleared_sealed = to_class != "sealed";
            if cleared_sealed {
                conn.execute(
                    "UPDATE question SET class = ?1, sealed_to = NULL, changed_at = ?2 WHERE id = ?3",
                    params![to_class, ts, record_id],
                )?;
                conn.execute(
                    "UPDATE claim SET class = ?1, sealed_to = NULL WHERE id = ?2",
                    params![to_class, record_id],
                )?;
                conn.execute(
                    "UPDATE piece SET class = ?1, sealed_to = NULL, changed_at = ?2 WHERE id = ?3",
                    params![to_class, ts, record_id],
                )?;
                conn.execute(
                    "UPDATE base SET class = ?1 WHERE id = ?2",
                    params![to_class, record_id],
                )?;
                conn.execute(
                    "UPDATE goal SET class = ?1, changed_at = ?2 WHERE id = ?3",
                    params![to_class, ts, record_id],
                )?;
            }
        }
        "class.changed" => {
            let record_id = req_str(d, "record", t)?;
            let to_class = req_str(d, "to", t)?;
            let sealed_to = if to_class == "sealed" {
                opt_nonempty_str(d, "sealed_to")
            } else {
                None
            };
            conn.execute(
                "UPDATE question SET class = ?1, sealed_to = ?2, changed_at = ?3 WHERE id = ?4",
                params![to_class, sealed_to, ts, record_id],
            )?;
            conn.execute(
                "UPDATE claim SET class = ?1, sealed_to = ?2 WHERE id = ?3",
                params![to_class, sealed_to, record_id],
            )?;
            conn.execute(
                "UPDATE piece SET class = ?1, sealed_to = ?2, changed_at = ?3 WHERE id = ?4",
                params![to_class, sealed_to, ts, record_id],
            )?;
            if to_class != "sealed" {
                conn.execute(
                    "UPDATE base SET class = ?1 WHERE id = ?2",
                    params![to_class, record_id],
                )?;
                conn.execute(
                    "UPDATE goal SET class = ?1, changed_at = ?2 WHERE id = ?3",
                    params![to_class, ts, record_id],
                )?;
            }
        }
        "question.created" => {
            let id = req_str(d, "id", t)?;
            let kind = req_str(d, "kind", t)?;
            let statement = req_str(d, "statement", t)?;
            let class = req_str(d, "class", t)?;
            let origin = req_str(d, "origin", t)?;
            let unsteered = d.get("unsteered").and_then(Value::as_bool).unwrap_or(false);
            let card_allowance = req_i64(d, "card_allowance", t)?;
            let state = opt_str(d, "state").unwrap_or("open");
            let sources = json_field_or(d, "sources", "[]")?;

            conn.execute(
                "INSERT INTO question \
                 (id, kind, statement, pool, price, target, class, sealed_to, card_allowance, \
                  state, origin, unsteered, base, goal, judge, sources, created_at, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
                params![
                    id,
                    kind,
                    statement,
                    opt_str(d, "pool"),
                    opt_str(d, "price"),
                    opt_f64(d, "target"),
                    class,
                    opt_str(d, "sealed_to"),
                    card_allowance,
                    state,
                    origin,
                    i64::from(unsteered),
                    opt_str(d, "base"),
                    opt_str(d, "goal"),
                    opt_str(d, "judge"),
                    sources,
                    ts,
                    ts,
                ],
            )?;
        }
        "question.changed" => {
            let id = req_str(d, "id", t)?;
            let pinned = d.get("pinned").and_then(Value::as_bool).map(i64::from);
            conn.execute(
                "UPDATE question SET \
                 state = COALESCE(?2, state), \
                 answer = COALESCE(?3, answer), \
                 reason = COALESCE(?4, reason), \
                 pinned = COALESCE(?5, pinned), \
                 price = COALESCE(?6, price), \
                 target = COALESCE(?7, target), \
                 failures = COALESCE(?8, failures), \
                 changed_at = ?9 \
                 WHERE id = ?1",
                params![
                    id,
                    opt_str(d, "state"),
                    opt_str(d, "answer"),
                    opt_str(d, "reason"),
                    pinned,
                    opt_str(d, "price"),
                    opt_f64(d, "target"),
                    opt_i64(d, "failures"),
                    ts,
                ],
            )?;
        }
        "leg.started" => {
            let id = req_str(d, "id", t)?;
            let purpose = opt_str(d, "purpose").unwrap_or("work");
            let question = opt_str(d, "question");
            let job = opt_str(d, "job");
            let family = req_str(d, "family", t)?;
            let provider = req_str(d, "provider", t)?;
            let model = req_str(d, "model", t)?;
            let tool_version = req_str(d, "tool_version", t)?;
            let base = opt_str(d, "base").unwrap_or("");
            let base_commit = opt_str(d, "commit").unwrap_or("");
            let brief_hash = opt_str(d, "brief").unwrap_or("");
            let quota_before = opt_json_str(d, "quota_before")?;
            let state = opt_str(d, "state").unwrap_or("starting");

            conn.execute(
                "INSERT INTO leg \
                 (id, question, purpose, job, family, provider, model, tool_version, base, base_commit, \
                  brief_hash, succeeds, session, state, started_at, quota_before) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                params![
                    id,
                    question,
                    purpose,
                    job,
                    family,
                    provider,
                    model,
                    tool_version,
                    base,
                    base_commit,
                    brief_hash,
                    opt_str(d, "succeeds"),
                    opt_str(d, "session"),
                    state,
                    ts,
                    quota_before,
                ],
            )?;
        }
        "leg.changed" => {
            let id = req_str(d, "id", t)?;
            let state = req_str(d, "state", t)?;
            conn.execute(
                "UPDATE leg SET state = ?2, session = COALESCE(?3, session) WHERE id = ?1",
                params![id, state, opt_str(d, "session")],
            )?;
        }
        "leg.ended" => {
            let id = req_str(d, "id", t)?;
            let state = req_str(d, "state", t)?;
            let end_class = req_str(d, "end_class", t)?;
            conn.execute(
                "UPDATE leg SET \
                 state = ?2, end_class = ?3, ended_at = ?4, \
                 agent_seconds = COALESCE(?5, agent_seconds), \
                 tokens = COALESCE(?6, tokens), \
                 quota_after = COALESCE(?7, quota_after), \
                 commit_hash = COALESCE(?8, commit_hash), \
                 result_hash = COALESCE(?9, result_hash), \
                 stream_hash = COALESCE(?10, stream_hash), \
                 raw_hash = COALESCE(?11, raw_hash) \
                 WHERE id = ?1",
                params![
                    id,
                    state,
                    end_class,
                    ts,
                    opt_f64(d, "agent_seconds"),
                    opt_json_str(d, "tokens")?,
                    opt_json_str(d, "quota_after")?,
                    opt_str(d, "commit"),
                    opt_str(d, "result"),
                    opt_str(d, "stream"),
                    opt_str(d, "raw"),
                ],
            )?;
        }
        "snapshot.committed" => {
            let leg = req_str(d, "leg", t)?;
            let commit = req_str(d, "commit", t)?;
            conn.execute(
                "UPDATE leg SET commit_hash = ?2 WHERE id = ?1",
                params![leg, commit],
            )?;
        }
        "request.received" => {
            let leg = req_str(d, "leg", t)?;
            let req_id = req_str(d, "request", t)?;
            let verb = req_str(d, "verb", t)?;
            let body = d.get("body").unwrap_or(&Value::Null);
            let body_hash = sha256_hex(to_canonical_json(body)?.as_bytes());
            conn.execute(
                "INSERT INTO request (leg, id, verb, body_hash, status, answer, received_at) \
                 VALUES (?1, ?2, ?3, ?4, 'received', '{}', ?5) \
                 ON CONFLICT(leg, id) DO NOTHING",
                params![leg, req_id, verb, body_hash, ts],
            )?;
        }
        "request.answered" => {
            let leg = req_str(d, "leg", t)?;
            let req_id = req_str(d, "request", t)?;
            let status = req_str(d, "status", t)?;
            let answer = d.get("answer").unwrap_or(&Value::Null);
            let answer_json = to_canonical_json(answer)?;
            conn.execute(
                "UPDATE request SET status = ?3, answer = ?4, answered_at = ?5 \
                 WHERE leg = ?1 AND id = ?2",
                params![leg, req_id, status, answer_json, ts],
            )?;
        }
        "artifact.built" => {
            let hash = req_str(d, "hash", t)?;
            let commit = req_str(d, "commit", t)?;
            let use_kind = req_str(d, "use", t)?;
            let toolchain = req_str(d, "toolchain", t)?;
            let flags = req_str(d, "flags", t)?;

            let sticky = matches!(use_kind, "ceiling" | "exploit")
                || is_never_exact_in_conn(conn, commit)?
                || is_never_exact_in_conn(conn, hash)?;
            let never_exact_int = i64::from(sticky);

            conn.execute(
                "INSERT INTO artifact \
                 (hash, commit_hash, use, never_exact, toolchain, flags, expected_path, log_hash, built_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) \
                 ON CONFLICT(hash) DO UPDATE SET \
                   never_exact = MAX(artifact.never_exact, excluded.never_exact), \
                   expected_path = COALESCE(excluded.expected_path, artifact.expected_path), \
                   log_hash = COALESCE(excluded.log_hash, artifact.log_hash)",
                params![
                    hash,
                    commit,
                    use_kind,
                    never_exact_int,
                    toolchain,
                    flags,
                    opt_str(d, "expected_path"),
                    opt_str(d, "log"),
                    ts,
                ],
            )?;

            // Propagate stickiness across every artifact sharing this commit hash.
            if sticky {
                conn.execute(
                    "UPDATE artifact SET never_exact = 1 WHERE commit_hash = ?1",
                    [commit],
                )?;
            }
        }
        "artifact.checked" => {
            let hash = req_str(d, "hash", t)?;
            let exact = req_bool(d, "exact", t)?;
            let checks = opt_json_str(d, "checks")?;
            // Note: never_exact is intentionally NEVER modified here.
            conn.execute(
                "UPDATE artifact SET exact = ?2, checks = COALESCE(?3, checks), \
                 log_hash = COALESCE(?4, log_hash) WHERE hash = ?1",
                params![hash, i64::from(exact), checks, opt_str(d, "log")],
            )?;
        }
        "base.changed" => {
            let id = req_str(d, "id", t)?;
            let commit = req_str(d, "commit", t)?;
            let artifact = req_str(d, "artifact", t)?;
            let origin = req_str(d, "origin", t)?;
            let lineage = req_str(d, "lineage", t)?;
            let class = req_str(d, "class", t)?;
            let pieces = json_field_or(d, "pieces", "[]")?;
            let owner_confirmed = d
                .get("owner_confirmed")
                .and_then(Value::as_bool)
                .map(i64::from);
            let audit = opt_str(d, "audit");

            conn.execute(
                "INSERT INTO base \
                 (id, commit_hash, artifact, origin, lineage, parent, pieces, verdict, class, \
                  owner_confirmed, audit, since) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) \
                 ON CONFLICT(id) DO UPDATE SET \
                   owner_confirmed = COALESCE(?13, base.owner_confirmed), \
                   audit = COALESCE(?11, base.audit), \
                   verdict = COALESCE(excluded.verdict, base.verdict)",
                params![
                    id,
                    commit,
                    artifact,
                    origin,
                    lineage,
                    opt_str(d, "parent"),
                    pieces,
                    opt_str(d, "verdict"),
                    class,
                    owner_confirmed.unwrap_or(0),
                    audit,
                    ts,
                    owner_confirmed,
                ],
            )?;

            // D11: on a base change, every price from another base becomes stale.
            conn.execute(
                "UPDATE claim SET stale = 1 WHERE kind = 'price' AND (base IS NULL OR base <> ?1)",
                [id],
            )?;
        }
        "series.opened" => {
            let id = req_str(d, "id", t)?;
            let use_kind = req_str(d, "use", t)?;
            let base = req_str(d, "base", t)?;
            let base_artifact = req_str(d, "base_artifact", t)?;
            let artifact = req_str(d, "artifact", t)?;
            let evaluator_id = req_str(d, "evaluator_id", t)?;
            let protocol_version = req_i64(d, "protocol_version", t)?;
            let judge_lock = req_str(d, "judge_lock", t)?;

            conn.execute(
                "INSERT INTO series \
                 (id, use, question, leg, request, base, base_artifact, artifact, \
                  evaluator_id, protocol_version, judge_lock, removes, blind_spot, opened_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    id,
                    use_kind,
                    opt_str(d, "question"),
                    opt_str(d, "leg"),
                    opt_str(d, "request"),
                    base,
                    base_artifact,
                    artifact,
                    evaluator_id,
                    protocol_version,
                    judge_lock,
                    opt_str(d, "removes"),
                    opt_str(d, "blind_spot"),
                    ts,
                ],
            )?;
            if let Some(goal) = opt_str(d, "goal") {
                upsert_state(conn, &format!("{SERIES_GOAL_KEY}{id}"), &json!(goal), ts)?;
            }
        }
        "job.created" => {
            let id = req_str(d, "id", t)?;
            let series = req_str(d, "series", t)?;
            let state = req_str(d, "state", t)?;
            let priority = req_i64(d, "priority", t)?;
            let commit = req_str(d, "commit", t)?;

            let (series_eval, series_proto): (String, i64) = conn.query_row(
                "SELECT evaluator_id, protocol_version FROM series WHERE id = ?1",
                [series],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let evaluator_id = opt_str(d, "evaluator_id").unwrap_or(&series_eval);
            let protocol_version = opt_i64(d, "protocol_version").unwrap_or(series_proto);

            let ended_at = if matches!(state, "done" | "refused" | "void") {
                Some(ts)
            } else {
                None
            };

            conn.execute(
                "INSERT INTO job \
                 (id, series, state, priority, commit_hash, arms, run_order, \
                  evaluator_id, protocol_version, created_at, ended_at, fault) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    id,
                    series,
                    state,
                    priority,
                    commit,
                    opt_json_str(d, "arms")?,
                    opt_json_str(d, "order")?,
                    evaluator_id,
                    protocol_version,
                    ts,
                    ended_at,
                    opt_str(d, "reason"),
                ],
            )?;
        }
        "job.changed" => {
            let id = req_str(d, "id", t)?;
            let state = opt_str(d, "state");
            let started_at = if state == Some("running") {
                Some(ts)
            } else {
                None
            };
            let ended_at = if matches!(state, Some("done" | "refused" | "void")) {
                Some(ts)
            } else {
                None
            };

            conn.execute(
                "UPDATE job SET \
                 state = COALESCE(?2, state), \
                 arms = COALESCE(?3, arms), \
                 run_order = COALESCE(?4, run_order), \
                 priority = COALESCE(?5, priority), \
                 fault = CASE WHEN ?2 IN ('ready', 'running') THEN NULL \
                              ELSE COALESCE(?6, fault) END, \
                 wait_s = COALESCE(?7, wait_s), \
                 held_s = COALESCE(?8, held_s), \
                 foreign_seen = COALESCE(?9, foreign_seen), \
                 raw_hash = COALESCE(?10, raw_hash), \
                 started_at = COALESCE(started_at, ?11), \
                 ended_at = COALESCE(?12, ended_at) \
                 WHERE id = ?1",
                params![
                    id,
                    state,
                    opt_json_str(d, "arms")?,
                    opt_json_str(d, "order")?,
                    opt_i64(d, "priority"),
                    opt_str(d, "reason"),
                    opt_f64(d, "wait_s"),
                    opt_f64(d, "held_s"),
                    opt_json_str(d, "foreign")?,
                    opt_str(d, "raw"),
                    started_at,
                    ended_at,
                ],
            )?;
        }
        "trial.recorded" => {
            let id = req_str(d, "id", t)?;
            let job_id = req_str(d, "job", t)?;
            let idx = req_i64(d, "index", t)?;
            let arm = req_str(d, "arm", t)?;
            let artifact = req_str(d, "artifact", t)?;
            let lead_in = req_bool(d, "lead_in", t)?;
            let interrupted = d
                .get("interrupted")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let role = match opt_str(d, "role") {
                Some(r) => r.to_string(),
                None => {
                    lookup_arm_role(conn, job_id, arm)?.unwrap_or_else(|| "unknown".to_string())
                }
            };

            conn.execute(
                "INSERT INTO trial \
                 (id, job, idx, arm, role, artifact, lead_in, interrupted, score, \
                  process_age_s, setup_s, path, start_temp_c, seconds, counters, \
                  telemetry_hash, pair, half, grades_hash, slot, action, started_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
                params![
                    id,
                    job_id,
                    idx,
                    arm,
                    role,
                    artifact,
                    i64::from(lead_in),
                    i64::from(interrupted),
                    opt_f64(d, "score"),
                    opt_f64(d, "process_age_s"),
                    opt_f64(d, "setup_s"),
                    opt_str(d, "path"),
                    opt_f64(d, "start_temp_c"),
                    opt_f64(d, "seconds"),
                    opt_json_str(d, "counters")?,
                    opt_str(d, "telemetry"),
                    opt_str(d, "pair"),
                    opt_str(d, "half"),
                    opt_str(d, "grades"),
                    opt_i64(d, "slot"),
                    opt_str(d, "action"),
                    opt_str(d, "started_at").unwrap_or(ts),
                ],
            )?;
        }
        "verdict.recorded" => {
            let id = req_str(d, "id", t)?;
            let series = req_str(d, "series", t)?;
            let outcome = req_str(d, "outcome", t)?;
            let mean = req_f64(d, "mean", t)?;
            let se = req_f64(d, "se", t)?;
            let jobs_val = d.get("jobs").ok_or_else(|| HxCoreError::InvalidEvent {
                event_type: t.to_string(),
                message: "missing required field 'jobs'".to_string(),
            })?;
            let jobs_arr = jobs_val
                .as_array()
                .ok_or_else(|| HxCoreError::InvalidEvent {
                    event_type: t.to_string(),
                    message: "'jobs' must be an array".to_string(),
                })?;
            let jobs_used = jobs_arr.len() as i64;
            let jobs_json = to_canonical_json(jobs_val)?;
            let plan_val = d.get("plan").ok_or_else(|| HxCoreError::InvalidEvent {
                event_type: t.to_string(),
                message: "missing required field 'plan'".to_string(),
            })?;
            let plan_json = to_canonical_json(plan_val)?;
            let protocol_version = req_i64(d, "protocol_version", t)?;
            let judge_lock = req_str(d, "judge_lock", t)?;
            let origin = req_str(d, "origin", t)?;
            let rung = opt_str(d, "rung");
            let tripwire = opt_str(d, "tripwire");
            let audit_author = d
                .get("audit_author")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let author_overlap = d
                .get("author_overlap")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let single_family = d
                .get("single_family")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mech_unknown = d
                .get("mechanism_unknown")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            conn.execute(
                "INSERT INTO verdict \
                 (id, series, outcome, mean, se, jobs_used, jobs, plan, \
                  protocol_version, judge_lock, origin, rung, tripwire, \
                  audit_author, author_overlap, single_family, mechanism_unknown, at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
                params![
                    id,
                    series,
                    outcome,
                    mean,
                    se,
                    jobs_used,
                    jobs_json,
                    plan_json,
                    protocol_version,
                    judge_lock,
                    origin,
                    rung,
                    tripwire,
                    i64::from(audit_author),
                    i64::from(author_overlap),
                    i64::from(single_family),
                    i64::from(mech_unknown),
                    ts,
                ],
            )?;
            if let Some(goal) = opt_str(d, "goal") {
                upsert_state(conn, &format!("{VERDICT_GOAL_KEY}{id}"), &json!(goal), ts)?;
            }
        }
        "claim.added" => {
            let id = req_str(d, "id", t)?;
            let kind = req_str(d, "kind", t)?;
            let statement = req_str(d, "statement", t)?;
            let origin = req_str(d, "origin", t)?;
            let class = req_str(d, "class", t)?;
            let evidence = json_field_or(d, "evidence", "[]")?;
            let topics = json_field_or(d, "topics", "[]")?;
            let killed_by = opt_str(d, "reason").or_else(|| opt_str(d, "killed_by"));
            let count_behind = opt_str(d, "count").or_else(|| opt_str(d, "count_behind"));

            conn.execute(
                "INSERT INTO claim \
                 (id, kind, statement, origin, written_by, leg, evidence, base, scope, topics, \
                  class, sealed_to, source_line, embargo, removed, value, se, jobs, pool, \
                  form, killed_by, depends_on, verdict, mechanism, count_behind, cheapest_test, \
                  judge, stage, direction, added_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30)",
                params![
                    id,
                    kind,
                    statement,
                    origin,
                    ev.by,
                    opt_str(d, "leg"),
                    evidence,
                    opt_str(d, "base"),
                    opt_str(d, "scope"),
                    topics,
                    class,
                    opt_str(d, "sealed_to"),
                    opt_str(d, "source_line"),
                    opt_str(d, "embargo"),
                    opt_str(d, "removed"),
                    opt_f64(d, "value"),
                    opt_f64(d, "se"),
                    opt_i64(d, "jobs"),
                    opt_str(d, "pool"),
                    opt_str(d, "form"),
                    killed_by,
                    opt_json_str(d, "depends_on")?,
                    opt_str(d, "verdict"),
                    opt_str(d, "mechanism"),
                    count_behind,
                    opt_str(d, "cheapest_test"),
                    opt_str(d, "judge"),
                    opt_str(d, "stage"),
                    opt_str(d, "direction"),
                    ts,
                ],
            )?;
        }
        "claim.changed" => {
            let id = req_str(d, "id", t)?;
            let stale = d.get("stale").and_then(Value::as_bool).map(i64::from);
            let withdrawn = d.get("withdrawn").and_then(Value::as_bool).map(i64::from);
            let has_embargo = d.get("embargo").is_some();
            let embargo = opt_str(d, "embargo");

            conn.execute(
                "UPDATE claim SET \
                 stale = COALESCE(?2, stale), \
                 withdrawn = COALESCE(?3, withdrawn), \
                 reopened_by = COALESCE(?4, reopened_by), \
                 embargo = CASE WHEN ?5 = 1 THEN ?6 ELSE embargo END \
                 WHERE id = ?1",
                params![
                    id,
                    stale,
                    withdrawn,
                    opt_str(d, "reopened_by"),
                    i64::from(has_embargo),
                    embargo,
                ],
            )?;
        }
        "quota.sampled" => {
            let provider = req_str(d, "provider", t)?;
            let win = req_str(d, "window", t)?;
            let used = req_f64(d, "used", t)?;
            let source = req_str(d, "source", t)?;
            let plannable = d
                .get("usable_for_planning")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            conn.execute(
                "INSERT INTO quota_sample \
                 (provider, win, used, resets_at, source, leg, plannable, observed_at, seq) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    provider,
                    win,
                    used,
                    opt_str(d, "resets_at"),
                    source,
                    opt_str(d, "leg"),
                    i64::from(plannable),
                    ts,
                    ev.seq as i64,
                ],
            )?;
        }
        "calibration.recorded" => {
            let id = req_str(d, "id", t)?;
            let lineage = req_str(d, "lineage", t)?;
            let evaluator_id = req_str(d, "evaluator_id", t)?;
            let local_mean = opt_f64(d, "local_mean").unwrap_or(0.0);
            let official_mean = opt_f64(d, "official_mean").unwrap_or(0.0);
            let offset = opt_f64(d, "offset").unwrap_or(0.0);
            let error = req_f64(d, "error", t)?;
            let trees = json_field_or(d, "trees", "[]")?;
            let series = json_field_or(d, "series", "[]")?;
            let kind = opt_str(d, "kind").unwrap_or("offset");

            conn.execute(
                "INSERT INTO calibration \
                 (id, lineage, evaluator_id, local_mean, official_mean, offset_value, \
                  error, trees, series, conditions, kind, from_metric, to_metric, \
                  slope, intercept, residual, points, state, at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",
                params![
                    id,
                    lineage,
                    evaluator_id,
                    local_mean,
                    official_mean,
                    offset,
                    error,
                    trees,
                    series,
                    opt_json_str(d, "conditions")?,
                    kind,
                    opt_str(d, "from_metric"),
                    opt_str(d, "to_metric"),
                    opt_f64(d, "slope"),
                    opt_f64(d, "intercept"),
                    opt_f64(d, "residual"),
                    opt_i64(d, "points"),
                    opt_str(d, "state"),
                    ts,
                ],
            )?;
        }
        "public.seen" => {
            let id = req_str(d, "id", t)?;
            let tree = req_str(d, "tree", t)?;
            let first_seen = req_str(d, "first_seen", t)?;
            let scores = json_field_or(d, "scores", "[]")?;
            let pieces = json_field_or(d, "pieces", "[]")?;

            conn.execute(
                "INSERT INTO public_item \
                 (id, tree, lineage, parent, first_seen, scores, pieces, note_hash) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8) \
                 ON CONFLICT(id) DO UPDATE SET \
                   lineage = COALESCE(excluded.lineage, public_item.lineage), \
                   parent = COALESCE(excluded.parent, public_item.parent), \
                   scores = excluded.scores, \
                   pieces = excluded.pieces, \
                   note_hash = COALESCE(excluded.note_hash, public_item.note_hash)",
                params![
                    id,
                    tree,
                    opt_str(d, "lineage"),
                    opt_str(d, "parent"),
                    first_seen,
                    scores,
                    pieces,
                    opt_str(d, "note"),
                ],
            )?;
        }
        "public.copied" => {
            let item = req_str(d, "item", t)?;
            let first_copy = to_canonical_json(d)?;
            conn.execute(
                "UPDATE public_item SET first_copy = COALESCE(first_copy, ?2) WHERE id = ?1",
                params![item, first_copy],
            )?;
        }
        "piece.changed" => {
            let id = req_str(d, "id", t)?;
            let state = req_str(d, "state", t)?;
            let patch_hash = opt_str(d, "patch").unwrap_or("");
            let switch = opt_str(d, "switch").unwrap_or("");
            let class = opt_str(d, "class").unwrap_or("private");

            conn.execute(
                "INSERT INTO piece \
                 (id, state, question, patch_hash, switch, value, se, base, verdict, class, sealed_to, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) \
                 ON CONFLICT(id) DO UPDATE SET \
                   state = excluded.state, \
                   question = COALESCE(excluded.question, piece.question), \
                   patch_hash = CASE WHEN excluded.patch_hash <> '' THEN excluded.patch_hash ELSE piece.patch_hash END, \
                   switch = CASE WHEN excluded.switch <> '' THEN excluded.switch ELSE piece.switch END, \
                   value = COALESCE(excluded.value, piece.value), \
                   se = COALESCE(excluded.se, piece.se), \
                   base = COALESCE(excluded.base, piece.base), \
                   verdict = COALESCE(excluded.verdict, piece.verdict), \
                   class = CASE WHEN ?13 = 1 THEN excluded.class ELSE piece.class END, \
                   sealed_to = COALESCE(excluded.sealed_to, piece.sealed_to), \
                   changed_at = excluded.changed_at",
                params![
                    id,
                    state,
                    opt_str(d, "question"),
                    patch_hash,
                    switch,
                    opt_f64(d, "value"),
                    opt_f64(d, "se"),
                    opt_str(d, "base"),
                    opt_str(d, "verdict"),
                    class,
                    opt_str(d, "sealed_to"),
                    ts,
                    i64::from(d.get("class").is_some()),
                ],
            )?;
        }
        "release.changed" => {
            let id = req_str(d, "id", t)?;
            let tree = req_str(d, "tree", t)?;
            let state = req_str(d, "state", t)?;

            conn.execute(
                "INSERT INTO release \
                 (id, tree, state, chance, approval, export_report_hash, official_id, result, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) \
                 ON CONFLICT(id) DO UPDATE SET \
                   state = excluded.state, \
                   chance = COALESCE(excluded.chance, release.chance), \
                   approval = COALESCE(excluded.approval, release.approval), \
                   export_report_hash = COALESCE(excluded.export_report_hash, release.export_report_hash), \
                   official_id = COALESCE(excluded.official_id, release.official_id), \
                   result = COALESCE(excluded.result, release.result), \
                   changed_at = excluded.changed_at",
                params![
                    id,
                    tree,
                    state,
                    opt_f64(d, "chance"),
                    opt_json_str(d, "approval")?,
                    opt_str(d, "export_report"),
                    opt_str(d, "official_id"),
                    opt_json_str(d, "result")?,
                    ts,
                ],
            )?;
        }
        // M5 events (docs/spec/02-data-model.md §12.3 & §12.5)
        "charter.recorded" => {
            let id = req_str(d, "id", t)?;
            let charter = req_str(d, "charter", t)?;
            let state = req_str(d, "state", t)?;
            let class = opt_str(d, "class").unwrap_or("private");
            conn.execute(
                "INSERT INTO goal (id, state, charter, done_rule, class, horizon, created_at, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    id,
                    state,
                    charter,
                    opt_json_str(d, "done_rule")?,
                    class,
                    opt_str(d, "horizon"),
                    ts,
                    ts,
                ],
            )?;
        }
        "charter.changed" => {
            let id = req_str(d, "id", t)?;
            conn.execute(
                "UPDATE goal SET \
                 state = COALESCE(?2, state), \
                 done_rule = COALESCE(?3, done_rule), \
                 charter = COALESCE(?4, charter), \
                 horizon = COALESCE(?5, horizon), \
                 class = COALESCE(?6, class), \
                 changed_at = ?7 \
                 WHERE id = ?1",
                params![
                    id,
                    opt_str(d, "state"),
                    opt_json_str(d, "done_rule")?,
                    opt_str(d, "charter"),
                    opt_str(d, "horizon"),
                    opt_str(d, "class"),
                    ts,
                ],
            )?;
        }
        "plan.recorded" => {
            let id = req_str(d, "id", t)?;
            let goal = req_str(d, "goal", t)?;
            let kind = req_str(d, "kind", t)?;
            let plan_hash = req_str(d, "plan", t)?;
            let valid = req_bool(d, "valid", t)?;
            conn.execute(
                "INSERT INTO plan (id, goal, kind, plan_hash, leg, valid, costs, at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    id,
                    goal,
                    kind,
                    plan_hash,
                    opt_str(d, "leg"),
                    i64::from(valid),
                    opt_json_str(d, "costs")?,
                    ts,
                ],
            )?;
        }
        "judge.changed" => {
            let id = req_str(d, "id", t)?;
            let goal = req_str(d, "goal", t)?;
            let state = req_str(d, "state", t)?;
            let version = opt_i64(d, "version").unwrap_or(1);
            let kind = opt_str(d, "kind").unwrap_or("program");
            let audit_uses = opt_i64(d, "audit_uses");
            let audit_uses_max = opt_i64(d, "audit_uses_max");

            conn.execute(
                "INSERT INTO judge \
                 (id, goal, version, kind, state, plan, lock_hash, report_hash, \
                  audit_uses, audit_uses_max, supersedes, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) \
                 ON CONFLICT(id) DO UPDATE SET \
                   state = excluded.state, \
                   kind = CASE WHEN ?13 = 1 THEN excluded.kind ELSE judge.kind END, \
                   plan = COALESCE(excluded.plan, judge.plan), \
                   lock_hash = COALESCE(excluded.lock_hash, judge.lock_hash), \
                   report_hash = COALESCE(excluded.report_hash, judge.report_hash), \
                   audit_uses = COALESCE(?14, judge.audit_uses), \
                   audit_uses_max = COALESCE(excluded.audit_uses_max, judge.audit_uses_max), \
                   supersedes = COALESCE(excluded.supersedes, judge.supersedes), \
                   changed_at = excluded.changed_at",
                params![
                    id,
                    goal,
                    version,
                    kind,
                    state,
                    opt_str(d, "plan"),
                    opt_str(d, "lock_hash"),
                    opt_str(d, "report"),
                    audit_uses.unwrap_or(0),
                    audit_uses_max,
                    opt_str(d, "supersedes"),
                    ts,
                    i64::from(d.get("kind").is_some()),
                    audit_uses,
                ],
            )?;
        }
        "judge.tested" => {
            let judge = req_str(d, "judge", t)?;
            let report = req_str(d, "report", t)?;
            conn.execute(
                "UPDATE judge SET report_hash = ?2, changed_at = ?3 WHERE id = ?1",
                params![judge, report, ts],
            )?;
            upsert_state(conn, &format!("judge_test:{judge}"), d, ts)?;
        }
        "exploit.changed" => {
            let id = req_str(d, "id", t)?;
            let judge = req_str(d, "judge", t)?;
            let state = req_str(d, "state", t)?;
            let mechanism = opt_str(d, "mechanism").unwrap_or("");
            let commit_hash = opt_str(d, "commit");
            let guarded_by = opt_str(d, "by");

            conn.execute(
                "INSERT INTO exploit (id, judge, state, mechanism, commit_hash, guarded_by) \
                 VALUES (?1,?2,?3,?4,?5,?6) \
                 ON CONFLICT(id) DO UPDATE SET \
                   state = excluded.state, \
                   mechanism = CASE WHEN excluded.mechanism <> '' THEN excluded.mechanism ELSE exploit.mechanism END, \
                   commit_hash = COALESCE(excluded.commit_hash, exploit.commit_hash), \
                   guarded_by = COALESCE(excluded.guarded_by, exploit.guarded_by)",
                params![id, judge, state, mechanism, commit_hash, guarded_by],
            )?;

            // Permanently mark any artifact built from this exploit commit as never_exact (D46).
            if let Some(commit) = commit_hash {
                conn.execute(
                    "UPDATE artifact SET never_exact = 1 WHERE commit_hash = ?1",
                    [commit],
                )?;
            }
        }
        "anchors.recorded" => {
            let id = req_str(d, "id", t)?;
            let goal = req_str(d, "goal", t)?;
            let set_hash = req_str(d, "hash", t)?;
            let items = json_field_or(d, "items", "[]")?;
            let pairs = json_field_or(d, "pairs", "[]")?;
            conn.execute(
                "INSERT INTO anchor_set (id, goal, set_hash, items, pairs, at) \
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![id, goal, set_hash, items, pairs, ts],
            )?;
        }
        "rating.recorded" => {
            let set_id = req_str(d, "set", t)?;
            let pair = req_str(d, "pair", t)?;
            let choice = req_str(d, "choice", t)?;
            let use_kind = req_str(d, "use", t)?;
            conn.execute(
                "INSERT INTO rating (set_id, pair, seq, choice, use, rated_at) \
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![set_id, pair, ev.seq as i64, choice, use_kind, ts],
            )?;
        }
        "action.changed" => {
            let id = req_str(d, "id", t)?;
            let goal = opt_str(d, "goal").unwrap_or("");
            let action_type = req_str(d, "type", t)?;
            let mode = req_str(d, "mode", t)?;
            let payload = req_str(d, "payload", t)?;
            let state = req_str(d, "state", t)?;
            let canary = d.get("canary").and_then(Value::as_bool).unwrap_or(false);

            conn.execute(
                "INSERT INTO action \
                 (id, goal, type, mode, payload, state, job, slot, outside_id, approval, canary, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) \
                 ON CONFLICT(id) DO UPDATE SET \
                   state = excluded.state, \
                   job = COALESCE(excluded.job, action.job), \
                   slot = COALESCE(excluded.slot, action.slot), \
                   outside_id = COALESCE(excluded.outside_id, action.outside_id), \
                   approval = COALESCE(excluded.approval, action.approval), \
                   canary = MAX(action.canary, excluded.canary), \
                   changed_at = excluded.changed_at",
                params![
                    id,
                    goal,
                    action_type,
                    mode,
                    payload,
                    state,
                    opt_str(d, "job"),
                    opt_i64(d, "slot"),
                    opt_str(d, "outside_id"),
                    opt_json_str(d, "approval")?,
                    i64::from(canary),
                    ts,
                ],
            )?;
        }
        "observation.recorded" => {
            let id = req_str(d, "id", t)?;
            let metric = req_str(d, "metric", t)?;
            let value = req_f64(d, "value", t)?;
            let source = req_str(d, "source", t)?;
            let unexplained = d
                .get("unexplained")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            conn.execute(
                "INSERT INTO observation \
                 (id, metric, value, source, action, horizon_s, unexplained, read_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    id,
                    metric,
                    value,
                    source,
                    opt_str(d, "action"),
                    opt_i64(d, "horizon_s"),
                    i64::from(unexplained),
                    ts,
                ],
            )?;
        }
        // M6 events (docs/spec/02-data-model.md §13.2 & §13.3)
        "strategist.woke" => {
            let id = req_str(d, "id", t)?;
            let goal = req_str(d, "goal", t)?;
            let trigger = req_str(d, "trigger", t)?;
            let provider = req_str(d, "provider", t)?;
            let model = req_str(d, "model", t)?;
            let tokens = opt_json_str(d, "tokens")?;
            let started_at = opt_str(d, "started_at").unwrap_or(ts);
            let ended_at = opt_str(d, "ended_at").or_else(|| {
                if d.get("end_class").is_some() {
                    Some(ts)
                } else {
                    None
                }
            });
            conn.execute(
                "INSERT INTO strategist_run \
                 (id, goal, trigger, provider, model, tokens, started_at, ended_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8) \
                 ON CONFLICT(id) DO UPDATE SET \
                   tokens = COALESCE(excluded.tokens, strategist_run.tokens), \
                   ended_at = COALESCE(excluded.ended_at, strategist_run.ended_at)",
                params![id, goal, trigger, provider, model, tokens, started_at, ended_at],
            )?;
            // Track strategist quota consumption if quota_before and quota_after are numeric.
            if let (Some(qb), Some(qa)) = (opt_f64(d, "quota_before"), opt_f64(d, "quota_after")) {
                let delta = (qa - qb).max(0.0);
                let state_key = format!("strategist_budget:{goal}");
                let prev: f64 = conn
                    .query_row(
                        "SELECT value FROM state WHERE key = ?1",
                        [&state_key],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.get("used").and_then(Value::as_f64))
                    .unwrap_or(0.0);
                upsert_state(conn, &state_key, &json!({"used": prev + delta}), ts)?;
            }
        }
        "strategist.noted" => {
            let id = req_str(d, "id", t)?;
            let goal = req_str(d, "goal", t)?;
            let run = req_str(d, "run", t)?;
            let notebook = req_str(d, "notebook", t)?;
            let valid = req_bool(d, "valid", t)?;
            let digest = opt_str(d, "digest");
            let compacted = d.get("compacted").and_then(Value::as_bool).unwrap_or(false);
            if valid {
                conn.execute(
                    "UPDATE strategist_run SET \
                     notebook_hash = ?2, \
                     digest_hash = COALESCE(?3, digest_hash), \
                     ended_at = COALESCE(ended_at, ?4) \
                     WHERE id = ?1",
                    params![run, notebook, digest, ts],
                )?;
                upsert_state(
                    conn,
                    &format!("strategist_note:{goal}"),
                    &json!({
                        "id": id,
                        "goal": goal,
                        "run": run,
                        "notebook": notebook,
                        "digest": digest,
                        "compacted": compacted,
                    }),
                    ts,
                )?;
            }
        }
        "proposal.changed" => {
            let id = req_str(d, "id", t)?;
            let goal = req_str(d, "goal", t)?;
            let action = req_str(d, "action", t)?;
            let state = req_str(d, "state", t)?;
            let payload_val = d.get("payload").unwrap_or(&Value::Null);
            let payload_json = to_canonical_json(payload_val)?;
            conn.execute(
                "INSERT INTO proposal \
                 (id, goal, run, action, state, payload, question, reason, created_at, changed_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) \
                 ON CONFLICT(id) DO UPDATE SET \
                   run = COALESCE(excluded.run, proposal.run), \
                   state = excluded.state, \
                   payload = CASE WHEN excluded.payload <> '{}' AND excluded.payload <> 'null' \
                             THEN excluded.payload ELSE proposal.payload END, \
                   question = COALESCE(excluded.question, proposal.question), \
                   reason = COALESCE(excluded.reason, proposal.reason), \
                   changed_at = excluded.changed_at",
                params![
                    id,
                    goal,
                    opt_str(d, "run"),
                    action,
                    state,
                    payload_json,
                    opt_str(d, "question"),
                    opt_str(d, "reason"),
                    ts,
                    ts,
                ],
            )?;
        }
        "debrief.recorded" => {
            let id = req_str(d, "id", t)?;
            let leg = req_str(d, "leg", t)?;
            let mode = req_str(d, "mode", t)?;
            let provider = req_str(d, "provider", t)?;
            let transcript_hash = req_str(d, "transcript", t)?;
            let started_at = opt_str(d, "started_at").unwrap_or(ts);
            let ended_at = opt_str(d, "ended_at").or(Some(ts));
            conn.execute(
                "INSERT INTO debrief \
                 (id, leg, mode, provider, transcript_hash, started_at, ended_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    id,
                    leg,
                    mode,
                    provider,
                    transcript_hash,
                    started_at,
                    ended_at
                ],
            )?;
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
        // Audit-only / state-tracked events without dedicated M0 tables:
        "clock.jumped"
        | "alert.sent"
        | "heartbeat.sent"
        | "start.refused"
        | "prediction.recorded"
        | "experiment.changed"
        | "blob.dropped" => {
            if t == "experiment.changed" {
                if let Some(id) = opt_str(d, "id") {
                    upsert_state(conn, &format!("experiment:{id}"), d, ts)?;
                }
            }
        }
        other => {
            return Err(HxCoreError::InvalidEvent {
                event_type: other.to_string(),
                message: format!("unhandled event type '{other}'"),
            });
        }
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

fn lookup_arm_role(conn: &Connection, job_id: &str, arm_name: &str) -> Result<Option<String>> {
    let arms_json: Option<String> = conn
        .query_row("SELECT arms FROM job WHERE id = ?1", [job_id], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(raw) = arms_json else {
        return Ok(None);
    };
    let val: Value = serde_json::from_str(&raw)?;
    if let Some(arr) = val.as_array() {
        for item in arr {
            if item.get("name").and_then(Value::as_str) == Some(arm_name) {
                if let Some(role) = item.get("role").and_then(Value::as_str) {
                    return Ok(Some(role.to_string()));
                }
            }
        }
    }
    Ok(None)
}

fn collect_event_blob_hashes(ev: &EventRecord, out: &mut BTreeSet<String>) {
    let blob_fields: &[&str] = match ev.event_type.as_str() {
        "ledger.repaired" => &["fragment"],
        "supervisor.started" => &["settings"],
        "pack.loaded" => &["config"],
        "doctor.recorded" => &["evidence"],
        "leg.started" => &["brief"],
        "leg.ended" => &["result", "stream", "raw"],
        "artifact.built" | "artifact.checked" => &["log"],
        "job.changed" => &["raw"],
        "trial.recorded" => &["telemetry", "grades"],
        "piece.changed" => &["patch"],
        "public.seen" => &["note"],
        "release.changed" => &["export_report"],
        "experiment.changed" => &["plan", "assignment", "result"],
        "charter.recorded" | "charter.changed" => &["charter"],
        "plan.recorded" => &["plan"],
        "judge.changed" => &["lock", "report"],
        "judge.tested" => &["report"],
        "strategist.noted" => &["notebook", "digest"],
        "debrief.recorded" => &["transcript"],
        _ => &[],
    };
    for &field in blob_fields {
        if let Some(s) = ev.data.get(field).and_then(Value::as_str) {
            if is_valid_sha256_hex(s) {
                out.insert(s.to_string());
            }
        }
    }
}

fn sqlite_value_to_json(v: rusqlite::types::ValueRef<'_>) -> Value {
    match v {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(i) => Value::from(i),
        rusqlite::types::ValueRef::Real(f) => Value::from(f),
        rusqlite::types::ValueRef::Text(bytes) => {
            Value::String(String::from_utf8_lossy(bytes).into_owned())
        }
        rusqlite::types::ValueRef::Blob(bytes) => Value::String(hex::encode(bytes)),
    }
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

fn opt_nonempty_str<'a>(d: &'a Value, field: &str) -> Option<&'a str> {
    opt_str(d, field).map(str::trim).filter(|s| !s.is_empty())
}

fn req_i64(d: &Value, field: &str, event_type: &str) -> Result<i64> {
    d.get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| HxCoreError::InvalidEvent {
            event_type: event_type.to_string(),
            message: format!("missing or non-integer required field '{field}'"),
        })
}

fn opt_i64(d: &Value, field: &str) -> Option<i64> {
    d.get(field).and_then(Value::as_i64)
}

fn req_f64(d: &Value, field: &str, event_type: &str) -> Result<f64> {
    d.get(field)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| HxCoreError::InvalidEvent {
            event_type: event_type.to_string(),
            message: format!("missing or non-finite numeric required field '{field}'"),
        })
}

fn opt_f64(d: &Value, field: &str) -> Option<f64> {
    d.get(field)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

fn req_bool(d: &Value, field: &str, event_type: &str) -> Result<bool> {
    d.get(field)
        .and_then(Value::as_bool)
        .ok_or_else(|| HxCoreError::InvalidEvent {
            event_type: event_type.to_string(),
            message: format!("missing or non-boolean required field '{field}'"),
        })
}

fn opt_json_str(d: &Value, field: &str) -> Result<Option<String>> {
    match d.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(to_canonical_json(v)?)),
    }
}

fn json_field_or(d: &Value, field: &str, default_json: &str) -> Result<String> {
    match d.get(field) {
        None | Some(Value::Null) => Ok(default_json.to_string()),
        Some(v) => to_canonical_json(v),
    }
}

/// Returns the list of all 28 SQLite table names (17 M0–M4 + 8 M5 + 3 M6) in alphabetical order.
pub fn all_table_names() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("action", "M5"),
        ("anchor_set", "M5"),
        ("artifact", "M0 helper"),
        ("base", "M0 helper"),
        ("calibration", "M0"),
        ("claim", "M0"),
        ("debrief", "M6"),
        ("exploit", "M5"),
        ("goal", "M5"),
        ("job", "M0"),
        ("judge", "M5"),
        ("leg", "M0"),
        ("meta", "M0 helper"),
        ("observation", "M5"),
        ("piece", "M2"),
        ("plan", "M5"),
        ("proposal", "M6"),
        ("public_item", "M2"),
        ("question", "M0"),
        ("quota_sample", "M0"),
        ("rating", "M5"),
        ("release", "M3"),
        ("request", "M1 helper"),
        ("series", "M0 helper"),
        ("state", "M0 helper"),
        ("strategist_run", "M6"),
        ("trial", "M0"),
        ("verdict", "M0 helper"),
    ])
}
