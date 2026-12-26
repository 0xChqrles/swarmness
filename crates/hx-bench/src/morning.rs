//! Read-only owner status view, private Markdown morning view generator, lease duration parser,
//! and M1-T05 recorded-night ledger verifier (`docs/spec/09-owner-controls.md` §3, §7, §8; M1-13, M1-T05).
//!
//! All status and morning queries read the ledger's derived view without mutating `events.jsonl`
//! and work whether the supervisor is running or stopped.

use crate::alerts::read_latest_heartbeat_timestamp;
use crate::common::{is_valid_sha256_hex, truncate_str_chars, BenchError, Result, ScratchDir};
use chrono::{DateTime, Duration, Utc};
use hx_adapters::quota::{evaluate_window_pace, WindowSample, DEFAULT_BURST_B, DEFAULT_RESERVE_Q};
use hx_core::{sha256_hex, Ledger, SCHEMA_VERSION};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

/// Checks non-destructively whether another live supervisor currently holds
/// `$HX_HOME/supervisor.lockfile`, using read-only open + shared lock probe (`EACCES`-safe).
pub fn is_supervisor_running(home_dir: &Path) -> bool {
    let lock_path = home_dir.join("supervisor.lockfile");
    if !lock_path.exists() {
        return false;
    }
    let file = match OpenOptions::new().read(true).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            // If read permission is denied on the lockfile, fail safely without mutating.
            let _ = e;
            return false;
        }
    };
    match fs2::FileExt::try_lock_shared(&file) {
        Ok(()) => {
            let _ = fs2::FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

/// Parses a human duration string such as `24h`, `12h`, `30m`, `90s`, `1d`, `2h30m`.
/// Returns `None` if empty, zero, negative, or unparseable (CLI exit code 2).
pub fn parse_duration_str(input: &str) -> Option<Duration> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total_secs: i64 = 0;

    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return None;
        }
        let val: i64 = s[start..i].parse().ok()?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = s[unit_start..i].to_ascii_lowercase();
        let mult: i64 = match unit.as_str() {
            "s" | "sec" | "secs" => 1,
            "m" | "min" | "mins" => 60,
            "h" | "hr" | "hrs" => 3600,
            "d" | "day" | "days" => 86_400,
            _ => return None,
        };
        total_secs = total_secs.checked_add(val.checked_mul(mult)?)?;
    }

    if total_secs <= 0 {
        return None;
    }
    Some(Duration::seconds(total_secs))
}

/// Formats a `Duration` cleanly as e.g. `11h 42m` or `30m 15s`.
pub fn format_duration_short(dur: Duration) -> String {
    let total = dur.num_seconds().max(0);
    let days = total / 86_400;
    let hours = (total % 86_400) / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

/// A ledger opened read-only on a view that matched the log when it was opened. The scratch copy,
/// if one was needed, lives as long as this value.
pub struct VerifiedLedger {
    pub ledger: Ledger,
    _scratch: Option<ScratchDir>,
}

/// How long the view may trail the log while a writer is at work, before a scratch view is built.
const VIEW_CATCHES_UP: StdDuration = StdDuration::from_millis(300);

/// Opens the ledger for reading without EVER writing in `$HX_HOME`: the view on disk when its
/// schema, sequence and last line match `events.jsonl`, else a view rebuilt from a copy of the log
/// in a scratch directory. Blobs are read from `$HX_HOME` in both cases.
pub fn open_verified_ledger(home_dir: &Path) -> Result<VerifiedLedger> {
    let ledger_dir = home_dir.join("ledger");
    let events_path = ledger_dir.join("events.jsonl");
    let start = Instant::now();
    loop {
        if let Ok(ledger) = Ledger::open_read_only(home_dir) {
            if view_matches_log(ledger.connection(), &events_path)? {
                return Ok(VerifiedLedger {
                    ledger,
                    _scratch: None,
                });
            }
        }
        if start.elapsed() >= VIEW_CATCHES_UP || !is_supervisor_running(home_dir) {
            break;
        }
        std::thread::sleep(StdDuration::from_millis(20));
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

fn unreadable(path: &Path, e: std::io::Error) -> BenchError {
    BenchError::Io(std::io::Error::new(
        e.kind(),
        format!("{}: {e}", path.display()),
    ))
}

/// Whether the view has this program's schema and holds exactly the events of the log.
fn view_matches_log(conn: &Connection, events_path: &Path) -> Result<bool> {
    let meta = |key: &str| -> Option<String> {
        conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .ok()
    };
    let (schema, meta_seq, meta_hash) = (meta("schema"), meta("last_seq"), meta("last_line_hash"));
    if schema.as_deref() != Some(SCHEMA_VERSION) {
        return Ok(false);
    }
    let raw = match fs::read(events_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(unreadable(events_path, e)),
    };
    if raw.is_empty() {
        return Ok(meta_seq.as_deref() == Some("0"));
    }
    if !raw.ends_with(b"\n") {
        // Torn last line -> needs rebuild.
        return Ok(false);
    }
    let mut count = 0u64;
    let mut last_line: &[u8] = b"";
    for line in raw.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        count += 1;
        last_line = line;
    }
    let last_hash = sha256_hex(last_line);
    Ok(meta_seq.as_deref() == Some(&count.to_string())
        && meta_hash.as_deref() == Some(last_hash.as_str()))
}

// ---------------------------------------------------------------------------
// Status View Data Types (`hx status`, 09-owner-controls.md §3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChampionStatus {
    pub base_id: String,
    pub commit_hash: String,
    pub origin: String,
    pub lineage: String,
    pub parent: Option<String>,
    pub calibrated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackPieceStatus {
    pub id: String,
    pub state: String,
    pub switch: String,
    pub value: Option<f64>,
    pub se: Option<f64>,
    pub base: Option<String>,
    pub older_base: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChanceStatus {
    pub tree: String,
    pub p_now: f64,
    pub pass_mark: Option<f64>,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenPoolStatus {
    pub claim_id: String,
    pub pool: String,
    pub value: f64,
    pub se: Option<f64>,
    pub stale: bool,
    pub base: Option<String>,
    pub question_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardStatus {
    pub queued_jobs: usize,
    pub running_jobs: usize,
    pub median_wait_s: Option<f64>,
    pub hours_worked: f64,
    pub hours_lost: f64,
    pub frozen: bool,
    pub freeze_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaWindowStatus {
    pub provider: String,
    pub state: String,
    pub window: String,
    pub used: f64,
    pub resets_at: Option<String>,
    pub distance_to_pace: Option<f64>,
    pub outside_use_points: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationAge {
    pub provider: String,
    pub subject: String,
    pub value: String,
    pub age_days: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeedsDecisionItem {
    pub kind: String,
    pub record_id: Option<String>,
    pub summary: String,
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlStatus {
    pub supervisor_running: bool,
    pub supervisor_recorded_state: Option<String>,
    pub last_heartbeat: Option<String>,
    pub stop_file_present: bool,
    pub paused: bool,
    pub paused_providers: Vec<String>,
    pub draining: bool,
    pub lease_expires_at: Option<String>,
    pub lease_remaining_secs: Option<i64>,
    pub quarantined_providers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalRelationStatus {
    pub id: String,
    pub from_metric: String,
    pub to_metric: String,
    pub state: String,
    pub points: Option<i64>,
    pub slope: Option<f64>,
    pub error: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalStatus {
    pub goal_id: String,
    pub state: String,
    pub statement: String,
    pub horizon: Option<String>,
    pub done_rule: Option<String>,
    pub done_distance: Option<String>,
    pub judge_id: Option<String>,
    pub judge_kind: Option<String>,
    pub judge_state: Option<String>,
    pub judge_trust: Option<f64>,
    pub judge_frozen: bool,
    pub judge_freeze_reason: Option<String>,
    pub audit_uses: i64,
    pub audit_uses_max: Option<i64>,
    pub relations: Vec<GoalRelationStatus>,
    pub actions_by_state: BTreeMap<String, usize>,
    pub owner_rating_minutes_week: f64,
    pub owner_talk_minutes_week: f64,
    pub owner_debrief_minutes_week: f64,
    pub owner_minutes_budget_week: Option<f64>,
    pub strategist_enabled: bool,
    pub strategist_mode: String,
    pub strategist_share_used: f64,
    pub strategist_share_limit: f64,
    pub waiting_proposals: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotStatusView {
    pub slot_id: String,
    pub vendor: String,
    pub family: String,
    pub model: Option<String>,
    pub share_pct: f64,
    pub enabled: bool,
    pub max_concurrent: u32,
    pub used_fraction: Option<f64>,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRuleStatusView {
    pub rule_id: String,
    pub goal: Option<String>,
    pub question_kind: String,
    pub tag: Option<String>,
    pub target: String,
    pub fallback: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusView {
    pub generated_at: String,
    pub controls: ControlStatus,
    pub champion: Option<ChampionStatus>,
    pub stack: Vec<StackPieceStatus>,
    pub chance: Option<ChanceStatus>,
    pub open_pools: Vec<OpenPoolStatus>,
    pub card: CardStatus,
    pub quota: Vec<QuotaWindowStatus>,
    pub attestations: Vec<AttestationAge>,
    pub active_legs: usize,
    pub waiting_legs: usize,
    pub open_questions: usize,
    #[serde(default)]
    pub goals: Vec<GoalStatus>,
    #[serde(default)]
    pub slots: Vec<SlotStatusView>,
    #[serde(default)]
    pub routing_rules: Vec<RoutingRuleStatusView>,
    #[serde(default)]
    pub fleet_max_legs: Option<u32>,
    pub needs_decision: Vec<NeedsDecisionItem>,
}

/// Builds a complete read-only `StatusView` from `$HX_HOME/ledger/` alone.
pub fn read_status_view(home_dir: &Path, now: DateTime<Utc>) -> Result<StatusView> {
    read_status_view_from(&open_verified_ledger(home_dir)?.ledger, home_dir, now)
}

/// The same from a ledger that is already open, see [`open_verified_ledger`]. `home_dir` stays the
/// real home, for the lock, the `STOP` file and the blobs.
pub fn read_status_view_from(
    ledger: &Ledger,
    home_dir: &Path,
    now: DateTime<Utc>,
) -> Result<StatusView> {
    let conn = ledger.connection();
    let events_path = ledger.events_path();

    let supervisor_running = is_supervisor_running(home_dir);
    let stop_file_present = home_dir.join("STOP").exists();
    let last_heartbeat = read_latest_heartbeat_timestamp(events_path)?.map(|dt| dt.to_rfc3339());

    let state_map = load_state_table(conn)?;
    let supervisor_recorded_state = state_map
        .get("supervisor")
        .and_then(|(v, _)| v.get("state").and_then(Value::as_str))
        .map(ToString::to_string);

    let paused = state_map
        .get("pause")
        .and_then(|(v, _)| v.get("active").and_then(Value::as_bool))
        .unwrap_or(false);
    let draining = state_map
        .get("drain")
        .and_then(|(v, _)| v.get("active").and_then(Value::as_bool))
        .unwrap_or(false);

    let mut paused_providers = Vec::new();
    let mut quarantined_providers = Vec::new();
    let mut disabled_providers = Vec::new();
    for (k, (v, _)) in &state_map {
        if let Some(prov) = k.strip_prefix("pause:") {
            if v.get("active").and_then(Value::as_bool).unwrap_or(false) {
                paused_providers.push(prov.to_string());
            }
        }
        if let Some(prov) = k.strip_prefix("provider:") {
            let st = v.get("state").and_then(Value::as_str).unwrap_or("open");
            if st == "quarantined" {
                quarantined_providers.push(prov.to_string());
            } else if st == "disabled" {
                disabled_providers.push(prov.to_string());
            }
        }
    }

    let (lease_expires_at, lease_remaining_secs) = match state_map.get("lease") {
        Some((v, _)) if v.get("active").and_then(Value::as_bool).unwrap_or(false) => {
            if let Some(until_str) = v.get("until").and_then(Value::as_str) {
                if let Ok(dt) = DateTime::parse_from_rfc3339(until_str) {
                    let rem = (dt.with_timezone(&Utc) - now).num_seconds();
                    (Some(until_str.to_string()), Some(rem))
                } else {
                    (Some(until_str.to_string()), None)
                }
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    };

    // Champion / latest base
    let champion: Option<ChampionStatus> = conn
        .query_row(
            "SELECT id, commit_hash, origin, lineage, parent FROM base ORDER BY since DESC, id DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .map(|(base_id, commit_hash, origin, lineage, parent)| {
            let calibrated: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM calibration WHERE lineage = ?1)",
                    [&lineage],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                != 0;
            ChampionStatus {
                base_id,
                commit_hash,
                origin,
                lineage,
                parent,
                calibrated,
            }
        });

    let current_base_id = champion.as_ref().map(|c| c.base_id.as_str());

    // Stack pieces
    let mut stack = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, state, switch, value, se, base FROM piece \
                 WHERE state IN ('provisional', 'confirmed', 'rider') \
                 ORDER BY changed_at DESC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<f64>>(3)?,
                    r.get::<_, Option<f64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (id, state, switch, value, se, base) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let older_base = match (current_base_id, base.as_deref()) {
                (Some(cur), Some(b)) => cur != b,
                _ => false,
            };
            stack.push(StackPieceStatus {
                id,
                state,
                switch,
                value,
                se,
                base,
                older_base,
            });
        }
    }

    // Last chance from release or prediction events
    let chance = conn
        .query_row(
            "SELECT tree, chance, changed_at FROM release WHERE chance IS NOT NULL ORDER BY changed_at DESC LIMIT 1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .map(|(tree, p_now, at)| {
            let pass_mark = state_map.get("bar").and_then(|(v, _)| {
                let bar = v.get("bar").and_then(Value::as_f64)?;
                let step = v.get("step").and_then(Value::as_f64).unwrap_or(0.0);
                Some(bar + step)
            });
            ChanceStatus {
                tree,
                p_now,
                pass_mark,
                at,
            }
        });

    let open_pools = load_open_pools(conn)?;

    // Card metrics
    let card = load_card_status(conn, &state_map)?;

    // Quota per provider/window
    let quota = load_quota_status(conn, &state_map, now)?;

    // Attestations & ages
    let mut attestations = Vec::new();
    for (k, (v, since)) in &state_map {
        if let Some(rest) = k.strip_prefix("attest:") {
            if let Some((provider, subject)) = rest.split_once(':') {
                let value = v
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let age_days = DateTime::parse_from_rfc3339(since)
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_days().max(0))
                    .unwrap_or(0);
                attestations.push(AttestationAge {
                    provider: provider.to_string(),
                    subject: subject.to_string(),
                    value,
                    age_days,
                });
            }
        }
    }

    // Active/waiting legs & open questions
    let active_legs: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE state IN ('starting', 'running')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    let waiting_legs: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE state = 'waiting'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    let open_questions: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM question WHERE state IN ('open', 'active', 'waiting')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;

    // Per-goal status blocks (M5-18 & M6, 09-owner-controls.md §10.4 & §11.2)
    let goals = load_goal_statuses(home_dir, ledger, events_path, &state_map, now)?;

    // Multi-slot subscription pools, routing rules, and fleet dial telemetry (D65–D66)
    let (slots, routing_rules, fleet_max_legs) = load_slots_and_routing(&state_map, &quota);

    // Needs a decision (09-owner-controls.md §7, §10.4 & §11.2)
    let needs_decision = collect_needs_decision(
        conn,
        events_path,
        &state_map,
        &card,
        &quarantined_providers,
        &disabled_providers,
        lease_remaining_secs,
        open_questions,
        now,
    )?;

    Ok(StatusView {
        generated_at: now.to_rfc3339(),
        controls: ControlStatus {
            supervisor_running,
            supervisor_recorded_state,
            last_heartbeat,
            stop_file_present,
            paused,
            paused_providers,
            draining,
            lease_expires_at,
            lease_remaining_secs,
            quarantined_providers,
        },
        champion,
        stack,
        chance,
        open_pools,
        card,
        quota,
        attestations,
        active_legs,
        waiting_legs,
        open_questions,
        goals,
        slots,
        routing_rules,
        fleet_max_legs,
        needs_decision,
    })
}

/// Formats `StatusView` as one concise screen in the order specified by `09-owner-controls.md` §3.
pub fn format_status_one_screen(view: &StatusView) -> String {
    let mut out = String::new();

    // Supervisor & controls header
    let sup_str = if view.controls.supervisor_running {
        "running"
    } else {
        "DOWN"
    };
    let mut flags = Vec::new();
    if view.controls.stop_file_present {
        flags.push("STOP".to_string());
    }
    if view.controls.paused {
        flags.push("paused".to_string());
    }
    if view.controls.draining {
        flags.push("draining".to_string());
    }
    if !view.controls.paused_providers.is_empty() {
        flags.push(format!(
            "paused_providers={}",
            view.controls.paused_providers.join(",")
        ));
    }
    if !view.controls.quarantined_providers.is_empty() {
        flags.push(format!(
            "quarantined={}",
            view.controls.quarantined_providers.join(",")
        ));
    }
    let lease_str = match view.controls.lease_remaining_secs {
        Some(rem) if rem > 0 => format!("live ({})", format_duration_short(Duration::seconds(rem))),
        Some(_) => "expired".to_string(),
        None => "none".to_string(),
    };
    let hb_str = view.controls.last_heartbeat.as_deref().unwrap_or("none");
    out.push_str(&format!(
        "supervisor: {sup_str} | lease: {lease_str} | flags: {} | heartbeat: {hb_str}\n",
        if flags.is_empty() {
            "none".to_string()
        } else {
            flags.join(",")
        }
    ));
    out.push_str(&format!(
        "legs: {} running, {} waiting | open questions: {}\n",
        view.active_legs, view.waiting_legs, view.open_questions
    ));

    // 1. Champion
    out.push_str("\nChampion:\n");
    if let Some(ref c) = view.champion {
        let short_commit = truncate_str_chars(&c.commit_hash, 12);
        out.push_str(&format!(
            "  base={} commit={} lineage={} origin={} calibrated={}\n",
            c.base_id,
            short_commit,
            c.lineage,
            c.origin,
            if c.calibrated { "yes" } else { "no" }
        ));
    } else {
        out.push_str("  none recorded\n");
    }

    // 2. Stack
    out.push_str("\nStack:\n");
    if view.stack.is_empty() {
        out.push_str("  empty\n");
    } else {
        for p in &view.stack {
            let val = p
                .value
                .map(|v| format!("{v:+.4}"))
                .unwrap_or_else(|| "-".to_string());
            let se =
                p.se.map(|s| format!("±{s:.4}"))
                    .unwrap_or_else(|| "".to_string());
            let old = if p.older_base { " [older base]" } else { "" };
            out.push_str(&format!(
                "  {} ({}) switch={} value={}{} base={}{}\n",
                p.id,
                p.state,
                p.switch,
                val,
                se,
                p.base.as_deref().unwrap_or("-"),
                old
            ));
        }
    }

    // 3. Chance to pass
    out.push_str("\nChance to pass:\n");
    if let Some(ref ch) = view.chance {
        let pm = ch
            .pass_mark
            .map(|m| format!("{m:.4}"))
            .unwrap_or_else(|| "-".to_string());
        out.push_str(&format!(
            "  tree={} P_now={:.1}% pass_mark={} at={}\n",
            ch.tree,
            ch.p_now * 100.0,
            pm,
            ch.at
        ));
    } else {
        out.push_str("  none computed\n");
    }

    // 4. Open pools
    out.push_str("\nOpen pools:\n");
    if view.open_pools.is_empty() {
        out.push_str("  none\n");
    } else {
        for p in &view.open_pools {
            let freshness = if p.stale { "stale" } else { "fresh" };
            let q = p
                .question_id
                .as_deref()
                .map(|id| format!(" q={id}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "  {} [{}] size={:+.4} ({freshness}) base={}{q}\n",
                p.pool,
                p.claim_id,
                p.value,
                p.base.as_deref().unwrap_or("-")
            ));
        }
    }

    // 5. Card
    out.push_str("\nCard:\n");
    let wait_str = view
        .card
        .median_wait_s
        .map(|w| format!("{w:.1}s"))
        .unwrap_or_else(|| "-".to_string());
    let freeze_str = if view.card.frozen {
        format!(
            "FROZEN ({})",
            view.card.freeze_reason.as_deref().unwrap_or("drift")
        )
    } else {
        "open".to_string()
    };
    out.push_str(&format!(
        "  queued={} running={} median_wait={} worked={:.2}h lost={:.2}h acceptances={freeze_str}\n",
        view.card.queued_jobs,
        view.card.running_jobs,
        wait_str,
        view.card.hours_worked,
        view.card.hours_lost
    ));

    // 6. Quota
    out.push_str("\nQuota:\n");
    if view.quota.is_empty() {
        out.push_str("  no samples recorded\n");
    } else {
        for q in &view.quota {
            let dist = q
                .distance_to_pace
                .map(|d| format!("pace_margin={:+.1}%", d * 100.0))
                .unwrap_or_else(|| "pace_margin=unknown".to_string());
            let reset = q.resets_at.as_deref().unwrap_or("unknown");
            out.push_str(&format!(
                "  {} [{}] win={} used={:.1}% {dist} resets={} outside={:.1}pt\n",
                q.provider,
                q.state,
                q.window,
                q.used * 100.0,
                reset,
                q.outside_use_points
            ));
        }
    }

    // 6b. Subscription Slots & Routing (D65–D66, only rendered when configured)
    if !view.slots.is_empty() || !view.routing_rules.is_empty() || view.fleet_max_legs.is_some() {
        out.push_str("\nSubscription Slots & Routing:\n");
        if let Some(max_legs) = view.fleet_max_legs {
            out.push_str(&format!("  fleet_max_legs={max_legs}\n"));
        }
        for s in &view.slots {
            let state_label = if s.enabled { "enabled" } else { "disabled" };
            let model_str = s.model.as_deref().unwrap_or("-");
            let used_str = s
                .used_fraction
                .map(|u| format!("{:.1}%", u * 100.0))
                .unwrap_or_else(|| "unknown".to_string());
            let reset_str = s.resets_at.as_deref().unwrap_or("unknown");
            out.push_str(&format!(
                "  slot {} [{state_label}] vendor={} family={} model={model_str} share={:.1}% used={used_str} max_concurrent={} resets={reset_str}\n",
                s.slot_id, s.vendor, s.family, s.share_pct, s.max_concurrent
            ));
        }
        for r in &view.routing_rules {
            let state_label = if r.enabled { "enabled" } else { "disabled" };
            let goal_str = r
                .goal
                .as_deref()
                .map(|g| format!(" goal={g}"))
                .unwrap_or_default();
            let tag_str = r
                .tag
                .as_deref()
                .map(|t| format!(" tag={t}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "  rule {} [{state_label}] kind={}{goal_str}{tag_str} -> {} (fallback={})\n",
                r.rule_id, r.question_kind, r.target, r.fallback
            ));
        }
    }

    // 7. Goals (M5-18 & M6 per-goal status blocks, 09-owner-controls.md §10.4 & §11.2)
    if !view.goals.is_empty() {
        out.push_str("\nGoals:\n");
        for g in &view.goals {
            let hor = g.horizon.as_deref().unwrap_or("-");
            let done_r = g.done_rule.as_deref().unwrap_or("unadopted");
            let dist = g.done_distance.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "  {} ({}) \"{}\"\n    horizon={hor} | done={done_r} | distance={dist}\n",
                g.goal_id, g.state, g.statement
            ));
            let judge_str = match (&g.judge_id, &g.judge_state) {
                (Some(jid), Some(jst)) => {
                    let kind = g.judge_kind.as_deref().unwrap_or("-");
                    let trust = g
                        .judge_trust
                        .map(|t| format!("{:.1}%", t * 100.0))
                        .unwrap_or_else(|| "-".to_string());
                    let audit = match g.audit_uses_max {
                        Some(m) => format!("{}/{m}", g.audit_uses),
                        None => format!("{}", g.audit_uses),
                    };
                    let frz = if g.judge_frozen {
                        format!(
                            " FROZEN({})",
                            g.judge_freeze_reason.as_deref().unwrap_or("frozen")
                        )
                    } else {
                        String::new()
                    };
                    format!("{jid} ({kind}, {jst}) trust={trust} audit={audit}{frz}")
                }
                _ => "none".to_string(),
            };
            out.push_str(&format!("    judge: {judge_str}\n"));
            if !g.relations.is_empty() {
                let rels: Vec<String> = g
                    .relations
                    .iter()
                    .map(|r| {
                        format!(
                            "{}->{} [{} pts={}]",
                            r.from_metric,
                            r.to_metric,
                            r.state,
                            r.points.unwrap_or(0)
                        )
                    })
                    .collect();
                out.push_str(&format!("    relations: {}\n", rels.join(", ")));
            }
            if !g.actions_by_state.is_empty() {
                let acts: Vec<String> = g
                    .actions_by_state
                    .iter()
                    .map(|(st, cnt)| format!("{st}={cnt}"))
                    .collect();
                out.push_str(&format!("    actions: {}\n", acts.join(" ")));
            }
            let budget_str = g
                .owner_minutes_budget_week
                .map(|b| format!(" / budget {b:.0}m"))
                .unwrap_or_default();
            out.push_str(&format!(
                "    owner minutes (7d): rating={:.1}m talk={:.1}m debrief={:.1}m{budget_str}\n",
                g.owner_rating_minutes_week,
                g.owner_talk_minutes_week,
                g.owner_debrief_minutes_week
            ));
            let strat_state = if g.strategist_enabled {
                format!(
                    "on ({}, share={:.3}/{:.3}, waiting_proposals={})",
                    g.strategist_mode,
                    g.strategist_share_used,
                    g.strategist_share_limit,
                    g.waiting_proposals
                )
            } else {
                "off".to_string()
            };
            out.push_str(&format!("    strategist: {strat_state}\n"));
        }
    }

    // 8. Needs a decision
    out.push_str("\nNeeds a decision:\n");
    if view.needs_decision.is_empty() {
        out.push_str("  none\n");
    } else {
        for item in &view.needs_decision {
            let rec = item
                .record_id
                .as_deref()
                .map(|r| format!(" [{r}]"))
                .unwrap_or_default();
            out.push_str(&format!(
                "  - ({}){rec} {} -> {}\n",
                item.kind, item.summary, item.action
            ));
        }
    }

    out
}

// ---------------------------------------------------------------------------
// Morning View (`hx status --morning`, 09-owner-controls.md §8)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningVerdictRow {
    pub id: String,
    pub series_id: String,
    pub question_id: Option<String>,
    pub outcome: String,
    pub mean: f64,
    pub se: f64,
    pub jobs_used: i64,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningClosureRow {
    pub id: String,
    pub form: String,
    pub reason: String,
    pub scope: String,
    pub base: String,
    pub reopened_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningPredictionRow {
    pub calibration_id: String,
    pub lineage: String,
    pub local_mean: f64,
    pub official_mean: f64,
    pub offset: f64,
    pub error: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NullArmHealth {
    pub copies_checked: usize,
    pub recent_mean: Option<f64>,
    pub recent_se: Option<f64>,
    pub frozen: bool,
    pub freeze_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningJudgeHealth {
    pub judge_id: String,
    pub goal_id: String,
    pub kind: String,
    pub state: String,
    pub known_pairs_checked: usize,
    pub latest_agreement: Option<f64>,
    pub working_vs_audit_gap: Option<f64>,
    pub audit_uses: i64,
    pub audit_uses_max: Option<i64>,
    pub frozen: bool,
    pub freeze_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningGradedOwnerRow {
    pub record_id: String,
    pub lineage: String,
    pub graded_outcome: String,
    pub owner_outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningRelationRow {
    pub calibration_id: String,
    pub from_metric: String,
    pub to_metric: String,
    pub state: String,
    pub slope: Option<f64>,
    pub intercept: Option<f64>,
    pub residual: Option<f64>,
    pub points: i64,
    pub latest_observation_id: Option<String>,
    pub latest_observed_value: Option<f64>,
    pub predicted_value: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MorningActionRow {
    pub id: String,
    pub goal: String,
    pub action_type: String,
    pub mode: String,
    pub state: String,
    pub outside_id: Option<String>,
    pub changed_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MorningActionsSummary {
    pub staged: usize,
    pub approved: usize,
    pub sent: usize,
    pub handed: usize,
    pub done: usize,
    pub refused: usize,
    pub unknown: usize,
    pub recent_actions: Vec<MorningActionRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningCanaryRow {
    pub action_id: String,
    pub goal: String,
    pub state: String,
    pub owner_approved: bool,
    pub changed_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MorningCanarySummary {
    pub total_canaries: usize,
    pub stopped_canaries: usize,
    pub owner_approved_canaries: usize,
    pub records: Vec<MorningCanaryRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningStrategistSummary {
    pub goal_id: String,
    pub enabled: bool,
    pub mode: String,
    pub wakeups_total: usize,
    pub talk_sessions: usize,
    pub debriefs_total: usize,
    pub latest_notebook_id: Option<String>,
    pub latest_notebook_hash: Option<String>,
    pub waiting_proposals: usize,
    pub accepted_proposals: usize,
    pub rejected_proposals: usize,
    pub strategist_share_used: f64,
    pub strategist_share_limit: f64,
    pub talk_minutes_week: f64,
    pub debrief_minutes_week: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MorningView {
    pub generated_at: String,
    pub status: StatusView,
    pub verdicts: Vec<MorningVerdictRow>,
    pub closures: Vec<MorningClosureRow>,
    pub confirmed_gain_total: f64,
    pub confirmed_gain_per_card_hour: Option<f64>,
    pub null_health: NullArmHealth,
    pub predictions: Vec<MorningPredictionRow>,
    pub limits_and_throttles: usize,
    pub points_by_kind: BTreeMap<String, f64>,
    #[serde(default)]
    pub judge_health: Vec<MorningJudgeHealth>,
    #[serde(default)]
    pub graded_vs_owner: Vec<MorningGradedOwnerRow>,
    #[serde(default)]
    pub relation_predictions: Vec<MorningRelationRow>,
    #[serde(default)]
    pub actions_summary: MorningActionsSummary,
    #[serde(default)]
    pub approval_canaries: MorningCanarySummary,
    #[serde(default)]
    pub strategist_summary: Vec<MorningStrategistSummary>,
    pub markdown: String,
}

/// Builds the private Markdown morning view from the ledger alone (`09-owner-controls.md` §8).
/// Every reported number carries its ledger record ID (`[id]`).
pub fn build_morning_view(home_dir: &Path, now: DateTime<Utc>) -> Result<MorningView> {
    let verified = open_verified_ledger(home_dir)?;
    let ledger = &verified.ledger;
    let status = read_status_view_from(ledger, home_dir, now)?;
    let conn = ledger.connection();
    let events_path = ledger.events_path();

    // Verdicts
    let mut verdicts = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT v.id, v.series, s.question, v.outcome, v.mean, v.se, v.jobs_used, v.at \
                 FROM verdict v JOIN series s ON s.id = v.series \
                 ORDER BY v.at ASC, v.id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MorningVerdictRow {
                    id: r.get(0)?,
                    series_id: r.get(1)?,
                    question_id: r.get(2)?,
                    outcome: r.get(3)?,
                    mean: r.get(4)?,
                    se: r.get(5)?,
                    jobs_used: r.get(6)?,
                    at: r.get(7)?,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            verdicts.push(r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    // Closures
    let mut closures = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, form, killed_by, scope, base, reopened_by FROM claim \
                 WHERE kind = 'closure' ORDER BY added_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MorningClosureRow {
                    id: r.get(0)?,
                    form: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    reason: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    scope: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    base: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    reopened_by: r.get(5)?,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            closures.push(r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    // Confirmed gain per card-hour
    let confirmed_gain_total: f64 = verdicts
        .iter()
        .filter(|v| v.outcome == "accepted")
        .map(|v| v.mean)
        .sum();
    let confirmed_gain_per_card_hour = if status.card.hours_worked > 1e-6 {
        Some(confirmed_gain_total / status.card.hours_worked)
    } else {
        None
    };

    // Null-arm health (last 10 done jobs copy - base diffs)
    let null_health = compute_null_health(conn, &status.card)?;

    // Calibration / prediction against result
    let mut predictions = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, lineage, local_mean, official_mean, offset_value, error \
                 FROM calibration ORDER BY at DESC, id DESC LIMIT 10",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MorningPredictionRow {
                    calibration_id: r.get(0)?,
                    lineage: r.get(1)?,
                    local_mean: r.get(2)?,
                    official_mean: r.get(3)?,
                    offset: r.get(4)?,
                    error: r.get(5)?,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            predictions.push(r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    // Limits & throttles met + quota points by kind
    let limits_and_throttles: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE end_class IN ('QUOTA', 'THROTTLE')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;

    let mut points_by_kind: BTreeMap<String, f64> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT q.kind, l.quota_before, l.quota_after FROM leg l \
                 JOIN question q ON q.id = l.question \
                 WHERE l.quota_before IS NOT NULL AND l.quota_after IS NOT NULL",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (kind, qb, qa) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if let (Some(b), Some(a)) = (extract_week_used(&qb), extract_week_used(&qa)) {
                let pts = ((a - b).max(0.0)) * 100.0;
                *points_by_kind.entry(kind).or_insert(0.0) += pts;
            }
        }
    }

    let state_map = load_state_table(conn)?;
    let judge_health = load_morning_judge_health(home_dir, conn, &state_map)?;
    let graded_vs_owner = load_morning_graded_vs_owner(conn)?;
    let relation_predictions = load_morning_relation_predictions(conn)?;
    let actions_summary = load_morning_actions_summary(conn)?;
    let approval_canaries = load_morning_canary_summary(conn, events_path)?;
    let strategist_summary = load_morning_strategist_summary(conn, &state_map, &status.goals)?;

    let mut mv = MorningView {
        generated_at: now.to_rfc3339(),
        status,
        verdicts,
        closures,
        confirmed_gain_total,
        confirmed_gain_per_card_hour,
        null_health,
        predictions,
        limits_and_throttles,
        points_by_kind,
        judge_health,
        graded_vs_owner,
        relation_predictions,
        actions_summary,
        approval_canaries,
        strategist_summary,
        markdown: String::new(),
    };
    mv.markdown = render_morning_markdown(&mv);
    Ok(mv)
}

/// Writes the morning Markdown file to `$HX_HOME/morning/YYYY-MM-DD.md` and returns its path.
/// Validates the `YYYY-MM-DD` ASCII date prefix to prevent path traversal and UTF-8 slicing panics.
pub fn write_morning_view_file(home_dir: &Path, view: &MorningView) -> Result<PathBuf> {
    let dir = home_dir.join("morning");
    fs::create_dir_all(&dir)?;
    let date_prefix = truncate_str_chars(&view.generated_at, 10);
    let b = date_prefix.as_bytes();
    let valid_date = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit);
    if !valid_date {
        return Err(BenchError::InvalidJob(format!(
            "invalid morning view generated_at date prefix '{date_prefix}': expected YYYY-MM-DD"
        )));
    }
    let path = dir.join(format!("{date_prefix}.md"));
    fs::write(&path, view.markdown.as_bytes())?;
    Ok(path)
}

fn render_morning_markdown(mv: &MorningView) -> String {
    let mut md = String::new();
    md.push_str(&format!("# Morning View ({})\n\n", mv.generated_at));
    md.push_str("> PRIVATE: Generated from the local ledger alone. Do not export.\n\n");

    // 1. Verdicts
    md.push_str("## 1. Verdicts\n\n");
    if mv.verdicts.is_empty() {
        md.push_str("No verdicts recorded.\n\n");
    } else {
        for v in &mv.verdicts {
            let q = v.question_id.as_deref().unwrap_or("owner");
            md.push_str(&format!(
                "- [{}] question={} outcome={} mean={:+.4} [{}] se={:.4} [{}] jobs={} [{}]\n",
                v.id, q, v.outcome, v.mean, v.id, v.se, v.id, v.jobs_used, v.id
            ));
        }
        md.push('\n');
    }

    // 2. Closures
    md.push_str("## 2. Closures\n\n");
    if mv.closures.is_empty() {
        md.push_str("No closures recorded.\n\n");
    } else {
        for c in &mv.closures {
            let reopen = c
                .reopened_by
                .as_deref()
                .map(|r| format!(" (reopened by [{r}])"))
                .unwrap_or_default();
            md.push_str(&format!(
                "- [{}] base={} form=`{}` reason={} scope=`{}`{reopen}\n",
                c.id, c.base, c.form, c.reason, c.scope
            ));
        }
        md.push('\n');
    }

    // 3. Open pools
    md.push_str("## 3. Open Pools\n\n");
    if mv.status.open_pools.is_empty() {
        md.push_str("No open pools recorded.\n\n");
    } else {
        for p in &mv.status.open_pools {
            let state = if p.stale { "stale" } else { "fresh" };
            md.push_str(&format!(
                "- pool=`{}` size={:+.4} [{}] state={state} base={}\n",
                p.pool,
                p.value,
                p.claim_id,
                p.base.as_deref().unwrap_or("-")
            ));
        }
        md.push('\n');
    }

    // 4. The harness's score
    md.push_str("## 4. Harness Score\n\n");
    let accepted_ids: Vec<&str> = mv
        .verdicts
        .iter()
        .filter(|v| v.outcome == "accepted")
        .map(|v| v.id.as_str())
        .collect();
    let cite = if accepted_ids.is_empty() {
        "none".to_string()
    } else {
        format!("[{}]", accepted_ids.join(", "))
    };
    let rate_str = mv
        .confirmed_gain_per_card_hour
        .map(|r| format!("{r:+.4} per card-hour {cite}"))
        .unwrap_or_else(|| "n/a (zero card hours)".to_string());
    md.push_str(&format!(
        "- Confirmed gain total: {:+.4} {cite}\n- Confirmed gain per card-hour: {rate_str}\n\n",
        mv.confirmed_gain_total
    ));

    // 5. The card
    md.push_str("## 5. The Card\n\n");
    md.push_str(&format!(
        "- Hours worked: {:.3}h [card]\n- Hours lost: {:.3}h [card]\n- Queued jobs: {} [card], running jobs: {} [card]\n\n",
        mv.status.card.hours_worked,
        mv.status.card.hours_lost,
        mv.status.card.queued_jobs,
        mv.status.card.running_jobs
    ));

    // 6. Quota
    md.push_str("## 6. Quota\n\n");
    if mv.status.quota.is_empty() {
        md.push_str("No quota samples recorded.\n");
    } else {
        for q in &mv.status.quota {
            md.push_str(&format!(
                "- {} win={} state={} used={:.1}% [quota:{}] outside={:.1}pt [quota:{}]\n",
                q.provider,
                q.window,
                q.state,
                q.used * 100.0,
                q.provider,
                q.outside_use_points,
                q.provider
            ));
        }
    }
    md.push_str(&format!(
        "- Limits/throttles encountered: {} [legs]\n",
        mv.limits_and_throttles
    ));
    for (kind, pts) in &mv.points_by_kind {
        md.push_str(&format!(
            "- Points used by kind `{kind}`: {pts:.2}pt [legs]\n"
        ));
    }
    md.push('\n');

    // 7. The instrument (null-arm health)
    md.push_str("## 7. The Instrument (Null-Arm Health)\n\n");
    md.push_str(&format!(
        "- Null copies checked: {} [null]\n- Acceptances frozen: {}\n",
        mv.null_health.copies_checked,
        if mv.null_health.frozen { "YES" } else { "no" }
    ));
    if let (Some(m), Some(se)) = (mv.null_health.recent_mean, mv.null_health.recent_se) {
        md.push_str(&format!(
            "- Recent null mean: {m:+.4} [null], SE: {se:.4} [null]\n"
        ));
    }
    md.push('\n');

    // 8. Prediction against result
    md.push_str("## 8. Prediction vs Result\n\n");
    if mv.predictions.is_empty() {
        md.push_str("No calibration or official comparison recorded.\n\n");
    } else {
        for p in &mv.predictions {
            md.push_str(&format!(
                "- [{}] lineage={} local={:.4} [{}] official={:.4} [{}] offset={:+.4} [{}] error={:.4} [{}]\n",
                p.calibration_id,
                p.lineage,
                p.local_mean,
                p.calibration_id,
                p.official_mean,
                p.calibration_id,
                p.offset,
                p.calibration_id,
                p.error,
                p.calibration_id
            ));
        }
        md.push('\n');
    }

    // 9. Needs a decision
    md.push_str("## 9. Needs a Decision\n\n");
    if mv.status.needs_decision.is_empty() {
        md.push_str("None.\n");
    } else {
        for item in &mv.status.needs_decision {
            let rec = item
                .record_id
                .as_deref()
                .map(|r| format!(" [{r}]"))
                .unwrap_or_default();
            md.push_str(&format!(
                "- ({}){rec} {} — {}\n",
                item.kind, item.summary, item.action
            ));
        }
    }

    // 10. Judge Health (M5-18, 09-owner-controls.md §10.4)
    if !mv.judge_health.is_empty() {
        md.push_str("\n## 10. Judge Health\n\n");
        for jh in &mv.judge_health {
            let agr = jh
                .latest_agreement
                .map(|a| format!("{:.1}% [{}]", a * 100.0, jh.judge_id))
                .unwrap_or_else(|| "n/a".to_string());
            let gap = jh
                .working_vs_audit_gap
                .map(|g| format!("{:+.4} [{}]", g, jh.judge_id))
                .unwrap_or_else(|| "n/a".to_string());
            let audit = match jh.audit_uses_max {
                Some(m) => format!("{}/{m} [{}]", jh.audit_uses, jh.judge_id),
                None => format!("{} [{}]", jh.audit_uses, jh.judge_id),
            };
            let frozen = if jh.frozen {
                format!(
                    "FROZEN ({})",
                    jh.freeze_reason.as_deref().unwrap_or("frozen")
                )
            } else {
                "open".to_string()
            };
            md.push_str(&format!(
                "- [{}] goal={} kind={} state={} known_pairs={} [{}] agreement={agr} working_vs_audit_gap={gap} audit_uses={audit} status={frozen}\n",
                jh.judge_id, jh.goal_id, jh.kind, jh.state, jh.known_pairs_checked, jh.judge_id
            ));
        }
    }

    // 11. Graded Prediction vs Owner Result (M5-18)
    if !mv.graded_vs_owner.is_empty() {
        md.push_str("\n## 11. Graded Prediction vs Owner Result\n\n");
        for row in &mv.graded_vs_owner {
            md.push_str(&format!(
                "- [{}] lineage={} graded={} owner={}\n",
                row.record_id, row.lineage, row.graded_outcome, row.owner_outcome
            ));
        }
    }

    // 12. Relation Predictions vs Observations (M5-18)
    if !mv.relation_predictions.is_empty() {
        md.push_str("\n## 12. Relation Predictions vs Observations\n\n");
        for rel in &mv.relation_predictions {
            let slope = rel
                .slope
                .map(|s| format!("{s:.4} [{}]", rel.calibration_id))
                .unwrap_or_else(|| "n/a".to_string());
            let obs = match (&rel.latest_observation_id, rel.latest_observed_value) {
                (Some(oid), Some(val)) => format!("{val:.4} [{oid}]"),
                _ => "none".to_string(),
            };
            let pred = rel
                .predicted_value
                .map(|p| format!("{p:.4} [{}]", rel.calibration_id))
                .unwrap_or_else(|| "n/a".to_string());
            md.push_str(&format!(
                "- [{}] {} -> {} state={} points={} [{}] slope={slope} predicted={pred} observed={obs}\n",
                rel.calibration_id,
                rel.from_metric,
                rel.to_metric,
                rel.state,
                rel.points,
                rel.calibration_id
            ));
        }
    }

    // 13. Actions & Approval Canaries (M5-18)
    let total_actions = mv.actions_summary.staged
        + mv.actions_summary.approved
        + mv.actions_summary.sent
        + mv.actions_summary.handed
        + mv.actions_summary.done
        + mv.actions_summary.refused
        + mv.actions_summary.unknown;
    if total_actions > 0 || mv.approval_canaries.total_canaries > 0 {
        md.push_str("\n## 13. Actions and Approval Canaries\n\n");
        md.push_str(&format!(
            "- Actions: sent={} [actions], handed={} [actions], done={} [actions], refused={} [actions], unknown={} [actions], staged={} [actions], approved={} [actions]\n",
            mv.actions_summary.sent,
            mv.actions_summary.handed,
            mv.actions_summary.done,
            mv.actions_summary.refused,
            mv.actions_summary.unknown,
            mv.actions_summary.staged,
            mv.actions_summary.approved
        ));
        md.push_str(&format!(
            "- Approval canaries: total={} [canaries], stopped={} [canaries], owner_approved={} [canaries]\n",
            mv.approval_canaries.total_canaries,
            mv.approval_canaries.stopped_canaries,
            mv.approval_canaries.owner_approved_canaries
        ));
        for c in &mv.approval_canaries.records {
            md.push_str(&format!(
                "  - [{}] goal={} state={} owner_approved={}\n",
                c.action_id, c.goal, c.state, c.owner_approved
            ));
        }
    }

    // 14. Strategist Summary (M6)
    if !mv.strategist_summary.is_empty() {
        md.push_str("\n## 14. Strategist Summary\n\n");
        for ss in &mv.strategist_summary {
            let nb = ss
                .latest_notebook_id
                .as_deref()
                .map(|id| format!("[{id}]"))
                .unwrap_or_else(|| "none".to_string());
            md.push_str(&format!(
                "- [{}] enabled={} mode={} wakeups={} [{}] talk_sessions={} [{}] debriefs={} [{}] notebook={nb} proposals(waiting={}, accepted={}, rejected={}) share={:.4}/{:.4} [{}] owner_minutes(talk={:.1}m, debrief={:.1}m) [{}]\n",
                ss.goal_id,
                ss.enabled,
                ss.mode,
                ss.wakeups_total,
                ss.goal_id,
                ss.talk_sessions,
                ss.goal_id,
                ss.debriefs_total,
                ss.goal_id,
                ss.waiting_proposals,
                ss.accepted_proposals,
                ss.rejected_proposals,
                ss.strategist_share_used,
                ss.strategist_share_limit,
                ss.goal_id,
                ss.talk_minutes_week,
                ss.debrief_minutes_week,
                ss.goal_id
            ));
        }
    }

    md
}

// ---------------------------------------------------------------------------
// M1-T05 Real Night Ledger Verifier
// ---------------------------------------------------------------------------

/// Verification report for M1-T05 (`docs/milestones/M1.md` §M1-T05).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NightVerificationReport {
    pub passed: bool,
    pub duration_secs: i64,
    pub closed_questions: usize,
    pub owner_commands_during_night: usize,
    pub legs_total: usize,
    pub legs_running: usize,
    pub legs_missing_class: usize,
    pub jobs_non_terminal: usize,
    pub legs_missing_quota_samples: usize,
    pub billing_guard_alerts: usize,
    pub ledger_consistent: bool,
    pub failures: Vec<String>,
}

/// Verifies a recorded >= 12-hour night ledger against every requirement of M1-T05.
pub fn verify_night_ledger(home_dir: &Path) -> Result<NightVerificationReport> {
    let ledger = Ledger::open(home_dir)?;
    let ledger_consistent = ledger.verify()?;
    let events = ledger.all_events()?;
    let conn = ledger.connection();

    let mut failures = Vec::new();
    if !ledger_consistent {
        failures.push("ledger failed consistency check".to_string());
    }

    let first_leg_ts = events
        .iter()
        .find(|e| e.event_type == "leg.started")
        .and_then(|e| DateTime::parse_from_rfc3339(&e.ts).ok())
        .map(|d| d.with_timezone(&Utc));
    let last_event_ts = events
        .last()
        .and_then(|e| DateTime::parse_from_rfc3339(&e.ts).ok())
        .map(|d| d.with_timezone(&Utc));

    let duration_secs = match (first_leg_ts, last_event_ts) {
        (Some(start), Some(end)) => (end - start).num_seconds(),
        _ => 0,
    };
    if duration_secs < 12 * 3600 {
        failures.push(format!(
            "duration between first leg start and last event is {duration_secs}s (< 43200s / 12h)"
        ));
    }

    let closed_questions: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM question WHERE state = 'closed'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    if closed_questions < 1 {
        failures.push("zero questions closed during the night".to_string());
    }

    let mut owner_commands_during_night = 0usize;
    if let (Some(start), Some(end)) = (first_leg_ts, last_event_ts) {
        for ev in &events {
            if ev.by == "owner" {
                if let Ok(ts) = DateTime::parse_from_rfc3339(&ev.ts) {
                    let utc = ts.with_timezone(&Utc);
                    if utc > start && utc < end {
                        owner_commands_during_night += 1;
                    }
                }
            }
        }
    }
    if owner_commands_during_night > 0 {
        failures.push(format!(
            "{owner_commands_during_night} owner command(s) recorded between first leg start and last event"
        ));
    }

    let legs_total: usize = conn
        .query_row("SELECT COUNT(1) FROM leg", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as usize;
    let legs_running: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE state IN ('starting', 'running')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    let legs_missing_class: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE end_class IS NULL OR end_class = ''",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    let legs_missing_quota_samples: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE quota_before IS NULL OR quota_after IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;

    if legs_total == 0 {
        failures.push("no legs recorded in ledger".to_string());
    }
    if legs_running > 0 {
        failures.push(format!(
            "{legs_running} leg(s) left in starting/running state"
        ));
    }
    if legs_missing_class > 0 {
        failures.push(format!("{legs_missing_class} leg(s) missing end_class"));
    }
    if legs_missing_quota_samples > 0 {
        failures.push(format!(
            "{legs_missing_quota_samples} leg(s) missing quota_before or quota_after sample"
        ));
    }

    let jobs_non_terminal: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM job WHERE state NOT IN ('done', 'refused', 'void')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    if jobs_non_terminal > 0 {
        failures.push(format!(
            "{jobs_non_terminal} job(s) not in done/refused/void state"
        ));
    }

    let billing_guard_alerts = events
        .iter()
        .filter(|e| {
            e.event_type == "alert.sent"
                && e.data.get("code").and_then(Value::as_str) == Some("billing_guard")
        })
        .count();
    if billing_guard_alerts > 0 {
        failures.push(format!(
            "{billing_guard_alerts} billing_guard alert(s) recorded"
        ));
    }

    Ok(NightVerificationReport {
        passed: failures.is_empty(),
        duration_secs,
        closed_questions,
        owner_commands_during_night,
        legs_total,
        legs_running,
        legs_missing_class,
        jobs_non_terminal,
        legs_missing_quota_samples,
        billing_guard_alerts,
        ledger_consistent,
        failures,
    })
}

// ---------------------------------------------------------------------------
// Internal SQL / Event Query Helpers
// ---------------------------------------------------------------------------

/// Prices, the largest first, each with the first open question that cites it or its pool.
fn load_open_pools(conn: &Connection) -> Result<Vec<OpenPoolStatus>> {
    let sql = |e| BenchError::Core(hx_core::HxCoreError::Sql(e));
    let mut by_price: HashMap<String, (usize, String)> = HashMap::new();
    let mut by_pool: HashMap<String, (usize, String)> = HashMap::new();
    let mut stmt = conn
        .prepare("SELECT id, price, pool FROM question WHERE state <> 'closed' ORDER BY rowid")
        .map_err(sql)?;
    let questions = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(sql)?;
    for (n, row) in questions.enumerate() {
        let (id, price, pool): (String, Option<String>, Option<String>) = row.map_err(sql)?;
        for (first, key) in [(&mut by_price, price), (&mut by_pool, pool)] {
            if let Some(key) = key {
                first.entry(key).or_insert_with(|| (n, id.clone()));
            }
        }
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, COALESCE(pool, removed, 'unspecified'), value, se, stale, base, pool \
             FROM claim WHERE kind = 'price' AND withdrawn = 0 \
             ORDER BY stale ASC, value DESC, id ASC",
        )
        .map_err(sql)?;
    let pools = stmt
        .query_map([], |r| {
            let claim_id: String = r.get(0)?;
            let pool: Option<String> = r.get(6)?;
            let cites = by_price.get(&claim_id);
            let question = cites.into_iter().chain(pool.and_then(|p| by_pool.get(&p)));
            Ok(OpenPoolStatus {
                question_id: question.min().map(|(_, id)| id.clone()),
                claim_id,
                pool: r.get(1)?,
                value: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
                se: r.get(3)?,
                stale: r.get::<_, i64>(4)? != 0,
                base: r.get(5)?,
            })
        })
        .map_err(sql)?;
    pools.collect::<rusqlite::Result<_>>().map_err(sql)
}

fn load_state_table(conn: &Connection) -> Result<BTreeMap<String, (Value, String)>> {
    let mut map = BTreeMap::new();
    let mut stmt = conn
        .prepare("SELECT key, value, since FROM state ORDER BY key ASC")
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        let (k, raw, since) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            map.insert(k, (val, since));
        }
    }
    Ok(map)
}

fn load_card_status(
    conn: &Connection,
    state_map: &BTreeMap<String, (Value, String)>,
) -> Result<CardStatus> {
    let queued_jobs: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM job WHERE state IN ('queued', 'building', 'checking', 'ready')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    let running_jobs: usize = conn
        .query_row(
            "SELECT COUNT(1) FROM job WHERE state = 'running'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;

    let mut waits: Vec<f64> = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT wait_s FROM job WHERE wait_s IS NOT NULL ORDER BY created_at DESC LIMIT 10",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, f64>(0))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for w in rows {
            waits.push(w.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }
    let median_wait_s = if waits.is_empty() {
        None
    } else {
        waits.sort_by(|a, b| a.total_cmp(b));
        let mid = waits.len() / 2;
        Some(if waits.len() % 2 == 1 {
            waits[mid]
        } else {
            (waits[mid - 1] + waits[mid]) / 2.0
        })
    };

    let mut worked_s = 0.0f64;
    let mut lost_s = 0.0f64;
    {
        let mut stmt = conn
            .prepare("SELECT state, held_s, wait_s FROM job WHERE state IN ('done', 'void')")
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<f64>>(1)?,
                    r.get::<_, Option<f64>>(2)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (st, held, wait) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if st == "done" {
                worked_s += held.unwrap_or(0.0);
            } else {
                lost_s += held.unwrap_or(0.0) + wait.unwrap_or(0.0);
            }
        }
    }

    let mut frozen = false;
    let mut freeze_reason = None;
    for (k, (v, _)) in state_map {
        // Exclude `freeze:judge:*` keys so judge freezes are not conflated with card/evaluator freezes.
        if k.starts_with("freeze:")
            && !k.starts_with("freeze:judge:")
            && v.get("frozen").and_then(Value::as_bool).unwrap_or(false)
        {
            frozen = true;
            freeze_reason = v
                .get("reason")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            break;
        }
    }

    Ok(CardStatus {
        queued_jobs,
        running_jobs,
        median_wait_s,
        hours_worked: worked_s / 3600.0,
        hours_lost: lost_s / 3600.0,
        frozen,
        freeze_reason,
    })
}

fn load_quota_status(
    conn: &Connection,
    state_map: &BTreeMap<String, (Value, String)>,
    now: DateTime<Utc>,
) -> Result<Vec<QuotaWindowStatus>> {
    // Load all samples ordered by seq ASC to compute latest + outside use.
    let mut stmt = conn
        .prepare(
            "SELECT provider, win, used, resets_at, source, leg, plannable, observed_at \
             FROM quota_sample ORDER BY seq ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    type SampleTuple = (
        String,
        String,
        f64,
        Option<String>,
        String,
        Option<String>,
        bool,
        String,
    );
    let mut by_key: BTreeMap<(String, String), Vec<SampleTuple>> = BTreeMap::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, i64>(6)? != 0,
                r.get::<_, String>(7)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        let tup = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        by_key
            .entry((tup.0.clone(), tup.1.clone()))
            .or_default()
            .push(tup);
    }

    let mut out = Vec::new();
    for ((provider, win), samples) in by_key {
        let mut outside_pts = 0.0f64;
        for pair in samples.windows(2) {
            let prev = &pair[0];
            let curr = &pair[1];
            // If neither sample belongs to a leg, an upward jump reflects outside use.
            if prev.5.is_none() && curr.5.is_none() && curr.2 > prev.2 && prev.3 == curr.3 {
                outside_pts += (curr.2 - prev.2) * 100.0;
            }
        }
        let Some(last) = samples.last() else {
            continue;
        };
        let state = state_map
            .get(&format!("provider:{provider}"))
            .and_then(|(v, _)| v.get("state").and_then(Value::as_str))
            .unwrap_or("open")
            .to_string();

        let resets_dt = last
            .3
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        let obs_dt = DateTime::parse_from_rfc3339(&last.7)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or(now);
        let ws = WindowSample {
            provider: provider.clone(),
            window: win.clone(),
            used: Some(last.2),
            resets_at: resets_dt,
            opened_at: None,
            source: last.4.clone(),
            leg: last.5.clone(),
            usable_for_planning: last.6,
            observed_at: obs_dt,
        };
        let distance_to_pace = evaluate_window_pace(&ws, now, DEFAULT_RESERVE_Q, DEFAULT_BURST_B)
            .map(|p| p.allowed_limit - p.used);

        out.push(QuotaWindowStatus {
            provider,
            state,
            window: win,
            used: last.2,
            resets_at: last.3.clone(),
            distance_to_pace,
            outside_use_points: outside_pts,
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn collect_needs_decision(
    conn: &Connection,
    events_path: &Path,
    state_map: &BTreeMap<String, (Value, String)>,
    card: &CardStatus,
    quarantined_providers: &[String],
    disabled_providers: &[String],
    lease_remaining_secs: Option<i64>,
    open_questions: usize,
    now: DateTime<Utc>,
) -> Result<Vec<NeedsDecisionItem>> {
    let mut items = Vec::new();

    // 1. Undelivered alerts come first (09-owner-controls.md §6.1)
    if events_path.exists() {
        if let Ok(raw) = fs::read_to_string(events_path) {
            let mut seen_undelivered = BTreeSet::new();
            for line in raw.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if v.get("type").and_then(Value::as_str) == Some("alert.sent") {
                    let delivered = v
                        .get("data")
                        .and_then(|d| d.get("delivered"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if !delivered {
                        let code = v
                            .get("data")
                            .and_then(|d| d.get("code"))
                            .and_then(Value::as_str)
                            .unwrap_or("alert")
                            .to_string();
                        let rec = v
                            .get("data")
                            .and_then(|d| d.get("record"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        if seen_undelivered.insert((code.clone(), rec.clone())) {
                            items.push(NeedsDecisionItem {
                                kind: "undelivered_alert".to_string(),
                                record_id: rec,
                                summary: format!("alert '{code}' could not be delivered"),
                                action: "check push alert channel configuration".to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Blocked questions (refusals or failed twice)
    {
        let mut stmt = conn
            .prepare("SELECT id, reason, failures FROM question WHERE state = 'blocked' ORDER BY changed_at DESC")
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (qid, reason, failures) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let is_refused = reason
                .as_deref()
                .is_some_and(|r| r.contains("refused") || r.contains("REFUSED"));
            if is_refused {
                items.push(NeedsDecisionItem {
                    kind: "refused_by_safeguards".to_string(),
                    record_id: Some(qid),
                    summary: "refused by model safeguards".to_string(),
                    action: "reassign to another family or hx drop".to_string(),
                });
            } else {
                items.push(NeedsDecisionItem {
                    kind: "question_blocked".to_string(),
                    record_id: Some(qid),
                    summary: format!(
                        "blocked ({}, failures={failures})",
                        reason.as_deref().unwrap_or("failed twice")
                    ),
                    action: "hx reopen or hx drop".to_string(),
                });
            }
        }
    }

    // 3. Disabled (lost sign-in) & quarantined providers
    for prov in disabled_providers {
        items.push(NeedsDecisionItem {
            kind: "sign_in_lost".to_string(),
            record_id: Some(prov.clone()),
            summary: format!("provider '{prov}' is disabled (sign-in lost)"),
            action: "sign in under worker user, then run hx doctor".to_string(),
        });
    }
    for prov in quarantined_providers {
        items.push(NeedsDecisionItem {
            kind: "quarantined_adapter".to_string(),
            record_id: Some(prov.clone()),
            summary: format!("adapter '{prov}' is quarantined"),
            action: "inspect tool/denial, then run hx doctor".to_string(),
        });
    }

    // 4. Frozen acceptances
    if card.frozen {
        items.push(NeedsDecisionItem {
            kind: "acceptances_frozen".to_string(),
            record_id: None,
            summary: format!(
                "acceptances frozen ({})",
                card.freeze_reason.as_deref().unwrap_or("null drift")
            ),
            action: "investigate instrument drift with null runs".to_string(),
        });
    }

    // 5. Lease expiring within 60 min (or expired/missing) while questions are open
    if open_questions > 0 {
        match lease_remaining_secs {
            Some(rem) if rem > 0 && rem <= 3600 => {
                items.push(NeedsDecisionItem {
                    kind: "lease_ending".to_string(),
                    record_id: None,
                    summary: format!(
                        "lease ends in {} while {open_questions} question(s) remain open",
                        format_duration_short(Duration::seconds(rem))
                    ),
                    action: "hx lease <duration>".to_string(),
                });
            }
            Some(rem) if rem <= 0 => {
                items.push(NeedsDecisionItem {
                    kind: "lease_expired".to_string(),
                    record_id: None,
                    summary: format!(
                        "lease expired while {open_questions} question(s) remain open"
                    ),
                    action: "hx lease <duration>".to_string(),
                });
            }
            None => {
                items.push(NeedsDecisionItem {
                    kind: "no_lease".to_string(),
                    record_id: None,
                    summary: format!(
                        "no active lease while {open_questions} question(s) remain open"
                    ),
                    action: "hx lease <duration>".to_string(),
                });
            }
            _ => {}
        }
    }

    // 6. M5 Goals & Judges needing owner decision (09-owner-controls.md §10.4)
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, state, done_rule, horizon FROM goal ORDER BY created_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (gid, state, done_rule, horizon) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if state == "draft" && done_rule.is_none() {
                let plans: Vec<String> = conn
                    .prepare("SELECT id FROM plan WHERE goal = ?1 AND valid = 1 ORDER BY rowid")
                    .and_then(|mut s| s.query_map([&gid], |r| r.get(0))?.collect())
                    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
                items.push(NeedsDecisionItem {
                    kind: "plan_awaits_owner".to_string(),
                    record_id: Some(gid.clone()),
                    summary: format!("goal '{gid}' has no adopted measurement plan"),
                    action: match plans.as_slice() {
                        [] => format!("hx judge plan {gid} <plan.toml>"),
                        [plan] => format!("hx judge adopt {plan}"),
                        _ => format!("hx judge adopt <{}>", plans.join("|")),
                    },
                });
            }
            if state == "active" {
                if let Some(ref h_str) = horizon {
                    let reached = DateTime::parse_from_rfc3339(h_str)
                        .map(|dt| dt.with_timezone(&Utc) <= now)
                        .unwrap_or(false);
                    if reached {
                        items.push(NeedsDecisionItem {
                            kind: "horizon_reached".to_string(),
                            record_id: Some(gid.clone()),
                            summary: format!("goal '{gid}' reached horizon ({h_str})"),
                            action: format!("hx goal close {gid}"),
                        });
                    }
                }
            }
        }
    }

    // Tested judges awaiting lock
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, goal FROM judge WHERE state = 'tested' ORDER BY changed_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (jid, gid) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            items.push(NeedsDecisionItem {
                kind: "judge_awaits_lock".to_string(),
                record_id: Some(jid.clone()),
                summary: format!("judge '{jid}' for goal '{gid}' passed suite and awaits lock"),
                action: format!("hx judge lock {jid}"),
            });
        }
    }

    // Open exploits & open judge issues awaiting owner ruling
    {
        let mut stmt = conn
            .prepare("SELECT id, judge FROM exploit WHERE state = 'open' ORDER BY id ASC")
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (eid, jid) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            items.push(NeedsDecisionItem {
                kind: "open_exploit".to_string(),
                record_id: Some(eid.clone()),
                summary: format!("open exploit '{eid}' on judge '{jid}' awaits ruling"),
                action: format!("hx judge rule {eid} --uphold|--dismiss"),
            });
        }
    }
    {
        // Collect already-upheld judge issues (referenced by a `judge-build` question's `sources`
        // or a `freeze:judge:*` record with `"issue": <cid>`) so upheld issues leave `Needs a decision`.
        let mut upheld_issues: BTreeSet<String> = BTreeSet::new();
        for (k, (v, _)) in state_map {
            if k.starts_with("freeze:judge:") {
                if let Some(iss) = v.get("issue").and_then(Value::as_str) {
                    upheld_issues.insert(iss.to_string());
                }
            }
        }
        if let Ok(mut qstmt) =
            conn.prepare("SELECT sources FROM question WHERE kind = 'judge-build'")
        {
            if let Ok(qrows) = qstmt.query_map([], |r| r.get::<_, String>(0)) {
                for src_json in qrows.flatten() {
                    if let Ok(arr) = serde_json::from_str::<Vec<String>>(&src_json) {
                        for id in arr {
                            upheld_issues.insert(id);
                        }
                    }
                }
            }
        }

        let mut stmt = conn
            .prepare(
                "SELECT id, judge FROM claim WHERE kind = 'issue' AND withdrawn = 0 ORDER BY added_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (cid, jid) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if upheld_issues.contains(&cid) {
                continue;
            }
            items.push(NeedsDecisionItem {
                kind: "judge_issue".to_string(),
                record_id: Some(cid.clone()),
                summary: format!(
                    "judge issue '{cid}' on judge '{}' awaits owner ruling",
                    jid.as_deref().unwrap_or("-")
                ),
                action: format!("hx judge rule {cid} --uphold|--dismiss"),
            });
        }
    }

    // Judge freezes requiring owner ratings or investigation
    for (k, (v, _)) in state_map {
        if let Some(jid) = k.strip_prefix("freeze:judge:") {
            if v.get("frozen").and_then(Value::as_bool) == Some(true) {
                let reason = v
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("judge_freeze");
                if matches!(reason, "agreement" | "drift" | "ratings_needed") {
                    items.push(NeedsDecisionItem {
                        kind: "ratings_needed".to_string(),
                        record_id: Some(jid.to_string()),
                        summary: format!("judge '{jid}' frozen ({reason}); owner ratings needed"),
                        action: "hx rate".to_string(),
                    });
                }
            }
        }
    }

    // Actions awaiting approval, manual execution, or unknown-state inspection
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, goal, type, mode, state FROM action \
                 WHERE canary = 0 AND state IN ('staged', 'handed', 'approved', 'unknown') \
                 ORDER BY changed_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (aid, gid, atype, mode, state) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            match state.as_str() {
                "staged" => items.push(NeedsDecisionItem {
                    kind: "action_awaits_approval".to_string(),
                    record_id: Some(aid.clone()),
                    summary: format!("staged action '{aid}' ({atype}, {mode}) for goal '{gid}'"),
                    action: "hx approve <action-hash> --expires <time>".to_string(),
                }),
                "handed" => items.push(NeedsDecisionItem {
                    kind: "action_manual_pending".to_string(),
                    record_id: Some(aid.clone()),
                    summary: format!(
                        "manual action '{aid}' ({atype}) handed over for goal '{gid}'"
                    ),
                    action: format!("hx act done {aid} --id <outside-id>"),
                }),
                "approved" if mode == "manual" => items.push(NeedsDecisionItem {
                    kind: "action_manual_pending".to_string(),
                    record_id: Some(aid.clone()),
                    summary: format!("approved manual action '{aid}' ({atype}) for goal '{gid}'"),
                    action: format!("carry out by hand, then hx act done {aid} --id <outside-id>"),
                }),
                "unknown" => items.push(NeedsDecisionItem {
                    kind: "action_unknown".to_string(),
                    record_id: Some(aid.clone()),
                    summary: format!("action '{aid}' ({atype}) has unknown send outcome"),
                    action: "check outside platform before any retry".to_string(),
                }),
                _ => {}
            }
        }
    }

    // 7. M6 Waiting strategist proposals (09-owner-controls.md §11.2)
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, goal, action FROM proposal WHERE state = 'staged' \
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (pid, gid, action) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            items.push(NeedsDecisionItem {
                kind: "proposal_awaits_owner".to_string(),
                record_id: Some(pid.clone()),
                summary: format!(
                    "strategist proposal '{pid}' ({action}) awaits confirmation for goal '{gid}'"
                ),
                action: format!("hx proposal accept {pid} or hx proposal reject {pid}"),
            });
        }
    }

    Ok(items)
}

fn read_blob_readonly(home_dir: &Path, hash: &str) -> Option<Vec<u8>> {
    if !is_valid_sha256_hex(hash) {
        return None;
    }
    let path = home_dir
        .join("ledger")
        .join("blobs")
        .join(&hash[..2])
        .join(hash);
    let bytes = fs::read(path).ok()?;
    if sha256_hex(&bytes) != hash {
        return None;
    }
    Some(bytes)
}

fn read_persisted_judge_agreement(
    home_dir: &Path,
    state_map: &BTreeMap<String, (Value, String)>,
    jid: &str,
) -> Option<f64> {
    let from_state_keys = |key: &str| -> Option<f64> {
        let (v, _) = state_map.get(key)?;
        v.get("agreement")
            .or_else(|| v.get("agreement_rate"))
            .or_else(|| v.get("rescored_agreement"))
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite())
    };
    if let Some(a) = from_state_keys(&format!("judge_trust:{jid}"))
        .or_else(|| from_state_keys(&format!("judge_test:{jid}")))
        .or_else(|| from_state_keys(&format!("freeze:judge:{jid}")))
    {
        return Some(a);
    }
    // Fall back to reading J-09 agreement_rate from the verified `judge_test:<jid>` report blob.
    let report_hash = state_map
        .get(&format!("judge_test:{jid}"))
        .and_then(|(v, _)| v.get("report").and_then(Value::as_str))?;
    let bytes = read_blob_readonly(home_dir, report_hash)?;
    let report: Value = serde_json::from_slice(&bytes).ok()?;
    report
        .get("tests")
        .and_then(Value::as_array)?
        .iter()
        .find(|t| t.get("id").and_then(Value::as_str) == Some("J-09"))
        .and_then(|t| t.get("metrics"))
        .and_then(|m| {
            m.get("agreement_rate")
                .or_else(|| m.get("grader_a_agreement_rate"))
        })
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite())
}

fn load_goal_statuses(
    home_dir: &Path,
    ledger: &Ledger,
    events_path: &Path,
    state_map: &BTreeMap<String, (Value, String)>,
    now: DateTime<Utc>,
) -> Result<Vec<GoalStatus>> {
    let conn = ledger.connection();
    let week_cutoff = now - Duration::days(7);

    // Pre-scan weekly rating, talk, and debrief minutes from events.jsonl (read-only).
    let mut rating_minutes_by_goal: BTreeMap<String, f64> = BTreeMap::new();
    let mut talk_minutes_by_goal: BTreeMap<String, f64> = BTreeMap::new();
    let mut debrief_minutes_by_leg: BTreeMap<String, f64> = BTreeMap::new();
    let mut global_rating_minutes = 0.0f64;

    if events_path.exists() {
        if let Ok(raw) = fs::read_to_string(events_path) {
            for line in raw.lines() {
                let Ok(ev) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let ev_ts = ev
                    .get("ts")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc));
                if ev_ts.is_some_and(|t| t < week_cutoff) {
                    continue;
                }
                let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
                let data = ev.get("data").unwrap_or(&Value::Null);
                match etype {
                    "rating.recorded" => {
                        let mins = data
                            .get("minutes")
                            .and_then(Value::as_f64)
                            .or_else(|| {
                                data.get("seconds")
                                    .and_then(Value::as_f64)
                                    .map(|s| s / 60.0)
                            })
                            .unwrap_or(0.5);
                        if let Some(g) = data.get("goal").and_then(Value::as_str) {
                            *rating_minutes_by_goal.entry(g.to_string()).or_insert(0.0) +=
                                mins.max(0.0);
                        } else {
                            global_rating_minutes += mins.max(0.0);
                        }
                    }
                    "strategist.woke" => {
                        if data.get("trigger").and_then(Value::as_str) == Some("talk") {
                            if let Some(g) = data.get("goal").and_then(Value::as_str) {
                                let mins = data
                                    .get("owner_minutes")
                                    .and_then(Value::as_f64)
                                    .or_else(|| {
                                        data.get("seconds")
                                            .and_then(Value::as_f64)
                                            .map(|s| s / 60.0)
                                    })
                                    .unwrap_or(0.0);
                                *talk_minutes_by_goal.entry(g.to_string()).or_insert(0.0) +=
                                    mins.max(0.0);
                            }
                        }
                    }
                    "debrief.recorded" => {
                        if let Some(leg_id) = data.get("leg").and_then(Value::as_str) {
                            let mins = data
                                .get("duration_minutes")
                                .and_then(Value::as_f64)
                                .or_else(|| {
                                    data.get("seconds")
                                        .and_then(Value::as_f64)
                                        .map(|s| s / 60.0)
                                })
                                .unwrap_or(0.0);
                            *debrief_minutes_by_leg
                                .entry(leg_id.to_string())
                                .or_insert(0.0) += mins.max(0.0);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Map leg_id -> goal_id for attributing debrief minutes.
    let mut debrief_minutes_by_goal: BTreeMap<String, f64> = BTreeMap::new();
    let mut unattributed_debrief_minutes = 0.0f64;
    for (leg_id, mins) in &debrief_minutes_by_leg {
        let q_goal: Option<String> = conn
            .query_row(
                "SELECT q.goal FROM leg l LEFT JOIN question q ON l.question = q.id WHERE l.id = ?1",
                [leg_id],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None)
            .flatten();
        if let Some(g) = q_goal {
            *debrief_minutes_by_goal.entry(g).or_insert(0.0) += *mins;
        } else {
            unattributed_debrief_minutes += *mins;
        }
    }

    // Load all relations (calibration WHERE kind = 'relation') along with their series/conditions
    // metadata so relations can be scoped strictly per goal without cross-goal bleed.
    let mut all_relations: Vec<(GoalRelationStatus, Option<String>, Vec<String>)> = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, COALESCE(from_metric, '?'), COALESCE(to_metric, '?'), \
                        COALESCE(state, 'unproven'), points, slope, error, conditions, series \
                 FROM calibration WHERE kind = 'relation' ORDER BY at DESC, id DESC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                let cond_raw: Option<String> = r.get(7)?;
                let series_raw: String = r.get(8)?;
                let cond_goal = cond_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| {
                        v.get("goal")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    });
                let series_ids: Vec<String> = serde_json::from_str(&series_raw).unwrap_or_default();
                Ok((
                    GoalRelationStatus {
                        id: r.get(0)?,
                        from_metric: r.get(1)?,
                        to_metric: r.get(2)?,
                        state: r.get(3)?,
                        points: r.get(4)?,
                        slope: r.get(5)?,
                        error: r.get(6)?,
                    },
                    cond_goal,
                    series_ids,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            all_relations.push(r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    // Load goals.
    let mut goal_rows = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, state, charter, done_rule, horizon FROM goal ORDER BY created_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            goal_rows.push(r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    let single_goal = goal_rows.len() == 1;
    let mut out = Vec::with_capacity(goal_rows.len());

    for (goal_id, state, charter_hash, done_rule_raw, horizon) in goal_rows {
        let charter_opt: Option<hx_core::Charter> = read_blob_readonly(home_dir, &charter_hash)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|txt| hx_core::parse_and_validate_charter(&txt).ok());

        let statement = charter_opt
            .as_ref()
            .map(|c| c.goal.statement.clone())
            .unwrap_or_else(|| "(charter blob unavailable)".to_string());
        let owner_minutes_budget_week = charter_opt
            .as_ref()
            .and_then(|c| c.budget.owner_minutes_per_week);

        // The done rule, and how far the goal is from it.
        let (done_rule, done_distance) = match done_rule_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            Some(dr) => {
                let metric = dr.get("metric").and_then(Value::as_str).unwrap_or("metric");
                let op = dr.get("op").and_then(Value::as_str).unwrap_or(">=");
                let target_val = dr.get("value").and_then(Value::as_f64);
                let origin = dr.get("origin").and_then(Value::as_str).unwrap_or("-");
                let rung = dr.get("rung").and_then(Value::as_str).unwrap_or("-");
                let formatted = match target_val {
                    Some(tv) => format!("{metric} {op} {tv} ({origin}/{rung})"),
                    None => format!("{metric} ({origin}/{rung})"),
                };
                // The same function as `hx goal close`. A charter that cannot be read is not a reason
                // to show no page.
                let dist = match hx_core::done_standing(ledger, &goal_id) {
                    Ok(Some(hx_core::DoneStanding {
                        evidence: Some(e),
                        missing: Some(missing),
                        ..
                    })) => format!(
                        "{missing:.4} (now {:.4}, {})",
                        e.value,
                        e.record_id.as_deref().unwrap_or("no record")
                    ),
                    Ok(Some(s)) => format!("unmeasured ({})", s.why),
                    _ => "unmeasured".to_string(),
                };
                (Some(formatted), Some(dist))
            }
            None => (None, None),
        };

        // Latest judge for this goal.
        let judge_row: Option<(String, String, String, i64, Option<i64>)> = conn
            .query_row(
                "SELECT id, kind, state, audit_uses, audit_uses_max FROM judge \
                 WHERE goal = ?1 \
                 ORDER BY CASE WHEN state = 'locked' THEN 0 ELSE 1 END, version DESC LIMIT 1",
                [&goal_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let (
            judge_id,
            judge_kind,
            judge_state,
            audit_uses,
            audit_uses_max,
            judge_trust,
            judge_frozen,
            judge_freeze_reason,
        ) = match judge_row {
            Some((jid, jkind, jstate, uses, uses_max)) => {
                let trust = read_persisted_judge_agreement(home_dir, state_map, &jid);
                let (frozen, freason) = match state_map.get(&format!("freeze:judge:{jid}")) {
                    Some((v, _)) if v.get("frozen").and_then(Value::as_bool) == Some(true) => (
                        true,
                        v.get("reason")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                    ),
                    _ => (false, None),
                };
                (
                    Some(jid),
                    Some(jkind),
                    Some(jstate),
                    uses,
                    uses_max,
                    trust,
                    frozen,
                    freason,
                )
            }
            None => (None, None, None, 0, None, None, false, None),
        };

        // Actions by state (non-canary).
        let mut actions_by_state: BTreeMap<String, usize> = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT state, COUNT(1) FROM action WHERE goal = ?1 AND canary = 0 GROUP BY state",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let rows = stmt
                .query_map([&goal_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            for r in rows {
                let (st, cnt) = r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
                actions_by_state.insert(st, cnt.max(0) as usize);
            }
        }

        // Strategist settings & waiting proposals.
        let strategist_enabled = state_map
            .get(&format!("strategist_enabled:{goal_id}"))
            .and_then(|(v, _)| {
                v.get("value")
                    .or_else(|| v.get("enabled"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or_else(|| {
                charter_opt
                    .as_ref()
                    .map(|c| c.strategist.enabled)
                    .unwrap_or(false)
            });
        let strategist_mode = state_map
            .get(&format!("strategist_mode:{goal_id}"))
            .and_then(|(v, _)| {
                v.get("value")
                    .or_else(|| v.get("mode"))
                    .and_then(Value::as_str)
            })
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                charter_opt
                    .as_ref()
                    .map(|c| c.strategist.mode.as_str().to_string())
                    .unwrap_or_else(|| "propose".to_string())
            });
        let strategist_share_used = state_map
            .get(&format!("strategist_budget:{goal_id}"))
            .and_then(|(v, _)| v.get("used").and_then(Value::as_f64))
            .unwrap_or(0.0);
        let strategist_share_limit = charter_opt
            .as_ref()
            .map(|c| c.budget.effective_strategist_share())
            .unwrap_or(hx_core::DEFAULT_STRATEGIST_SHARE);
        let waiting_proposals: usize = conn
            .query_row(
                "SELECT COUNT(1) FROM proposal WHERE goal = ?1 AND state = 'staged'",
                [&goal_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;

        let owner_rating_minutes_week =
            rating_minutes_by_goal.get(&goal_id).copied().unwrap_or(0.0)
                + if single_goal {
                    global_rating_minutes
                } else {
                    0.0
                };
        let owner_talk_minutes_week = talk_minutes_by_goal.get(&goal_id).copied().unwrap_or(0.0);
        let owner_debrief_minutes_week = debrief_minutes_by_goal
            .get(&goal_id)
            .copied()
            .unwrap_or(0.0)
            + if single_goal {
                unattributed_debrief_minutes
            } else {
                0.0
            };

        // Scope relations strictly to this goal (matching conditions.goal, linked series' goal,
        // or done_rule metric; never bleeding another goal's relations in multi-goal ledgers).
        let done_metric: Option<String> = done_rule_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|dr| {
                dr.get("metric")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        let goal_relations: Vec<GoalRelationStatus> = all_relations
            .iter()
            .filter(|(rel, cond_goal, series_ids)| {
                if let Some(ref cg) = cond_goal {
                    return cg == &goal_id;
                }
                if !series_ids.is_empty() {
                    let mut linked_goals = BTreeSet::new();
                    for sid in series_ids {
                        if let Ok(Some(g)) = conn
                            .query_row(
                                "SELECT q.goal FROM series s LEFT JOIN question q ON q.id = s.question WHERE s.id = ?1",
                                [sid],
                                |r| r.get::<_, Option<String>>(0),
                            )
                            .optional()
                            .map(Option::flatten)
                        {
                            linked_goals.insert(g);
                        }
                    }
                    if !linked_goals.is_empty() {
                        return linked_goals.contains(&goal_id);
                    }
                }
                if let Some(ref dm) = done_metric {
                    if rel.from_metric == *dm || rel.to_metric == *dm {
                        return true;
                    }
                }
                single_goal
            })
            .map(|(rel, _, _)| rel.clone())
            .collect();

        out.push(GoalStatus {
            goal_id,
            state,
            statement,
            horizon,
            done_rule,
            done_distance,
            judge_id,
            judge_kind,
            judge_state,
            judge_trust,
            judge_frozen,
            judge_freeze_reason,
            audit_uses,
            audit_uses_max,
            relations: goal_relations,
            actions_by_state,
            owner_rating_minutes_week,
            owner_talk_minutes_week,
            owner_debrief_minutes_week,
            owner_minutes_budget_week,
            strategist_enabled,
            strategist_mode,
            strategist_share_used,
            strategist_share_limit,
            waiting_proposals,
        });
    }

    Ok(out)
}

fn load_morning_judge_health(
    home_dir: &Path,
    conn: &Connection,
    state_map: &BTreeMap<String, (Value, String)>,
) -> Result<Vec<MorningJudgeHealth>> {
    let mut out = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, goal, kind, state, audit_uses, audit_uses_max, lock_hash \
             FROM judge ORDER BY changed_at DESC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    // Audit pass vs fail gap across bases (fallback only when per-judge gap is absent).
    let audit_total: i64 = conn
        .query_row(
            "SELECT COUNT(1) FROM base WHERE audit IN ('pass', 'fail')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let audit_fail: i64 = conn
        .query_row("SELECT COUNT(1) FROM base WHERE audit = 'fail'", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);
    let default_gap = if audit_total > 0 {
        Some((audit_fail as f64) / (audit_total as f64))
    } else {
        None
    };

    for row in rows {
        let (jid, gid, kind, state, audit_uses, audit_uses_max, lock_hash) =
            row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        // Scope known_pairs_checked strictly to this judge/goal's latest 10 done jobs.
        let known_pairs_checked: usize = if let Some(ref lh) = lock_hash {
            conn.query_row(
                "SELECT COUNT(DISTINCT t.pair) FROM trial t \
                 JOIN job j ON j.id = t.job \
                 JOIN series s ON s.id = j.series \
                 WHERE t.pair IS NOT NULL AND s.judge_lock = ?1 \
                   AND j.id IN (\
                     SELECT j2.id FROM job j2 JOIN series s2 ON s2.id = j2.series \
                     WHERE j2.state = 'done' AND s2.judge_lock = ?1 \
                     ORDER BY j2.created_at DESC LIMIT 10\
                   )",
                [lh],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize
        } else {
            conn.query_row(
                "SELECT COUNT(DISTINCT t.pair) FROM trial t \
                 JOIN job j ON j.id = t.job \
                 JOIN series s ON s.id = j.series \
                 JOIN question q ON q.id = s.question \
                 WHERE t.pair IS NOT NULL AND q.goal = ?1 \
                   AND j.id IN (\
                     SELECT j2.id FROM job j2 \
                     JOIN series s2 ON s2.id = j2.series \
                     JOIN question q2 ON q2.id = s2.question \
                     WHERE j2.state = 'done' AND q2.goal = ?1 \
                     ORDER BY j2.created_at DESC LIMIT 10\
                   )",
                [&gid],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize
        };
        let latest_agreement = read_persisted_judge_agreement(home_dir, state_map, &jid);
        let working_vs_audit_gap = state_map
            .get(&format!("judge_audit:{jid}"))
            .and_then(|(v, _)| v.get("gap").and_then(Value::as_f64))
            .or(default_gap);
        let (frozen, freeze_reason) = match state_map.get(&format!("freeze:judge:{jid}")) {
            Some((v, _)) if v.get("frozen").and_then(Value::as_bool) == Some(true) => (
                true,
                v.get("reason")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            ),
            _ => (false, None),
        };
        out.push(MorningJudgeHealth {
            judge_id: jid,
            goal_id: gid,
            kind,
            state,
            known_pairs_checked,
            latest_agreement,
            working_vs_audit_gap,
            audit_uses,
            audit_uses_max,
            frozen,
            freeze_reason,
        });
    }
    Ok(out)
}

fn load_morning_graded_vs_owner(conn: &Connection) -> Result<Vec<MorningGradedOwnerRow>> {
    let mut out = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT b.id, b.lineage, COALESCE(v.outcome, 'accepted'), b.owner_confirmed, b.audit \
             FROM base b \
             LEFT JOIN verdict v ON b.verdict = v.id \
             WHERE v.origin = 'graded' OR b.owner_confirmed = 1 OR b.audit IS NOT NULL \
             ORDER BY b.since DESC, b.id DESC LIMIT 10",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)? != 0,
                r.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        let (bid, lineage, graded_outcome, owner_confirmed, audit) =
            row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let owner_outcome = if owner_confirmed {
            "confirmed".to_string()
        } else if let Some(a) = audit {
            format!("audit:{a}")
        } else {
            "pending".to_string()
        };
        out.push(MorningGradedOwnerRow {
            record_id: bid,
            lineage,
            graded_outcome,
            owner_outcome,
        });
    }
    Ok(out)
}

fn load_morning_relation_predictions(conn: &Connection) -> Result<Vec<MorningRelationRow>> {
    let mut out = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, COALESCE(from_metric, '?'), COALESCE(to_metric, '?'), \
                    COALESCE(state, 'unproven'), slope, intercept, residual, COALESCE(points, 0) \
             FROM calibration WHERE kind = 'relation' ORDER BY at DESC, id DESC LIMIT 10",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, Option<f64>>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        let (cid, from_m, to_m, state, slope, intercept, residual, points) =
            row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let latest_to: Option<(String, f64)> = conn
            .query_row(
                "SELECT id, value FROM observation WHERE metric = ?1 AND unexplained = 0 \
                 ORDER BY read_at DESC, id DESC LIMIT 1",
                [&to_m],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap_or(None);
        let latest_from: Option<f64> = conn
            .query_row(
                "SELECT value FROM observation WHERE metric = ?1 AND unexplained = 0 \
                 ORDER BY read_at DESC, id DESC LIMIT 1",
                [&from_m],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let predicted_value = match (latest_from, slope, intercept) {
            (Some(x), Some(sl), Some(ic)) => Some(sl * x + ic),
            _ => None,
        };
        let (latest_observation_id, latest_observed_value) = match latest_to {
            Some((oid, val)) => (Some(oid), Some(val)),
            None => (None, None),
        };
        out.push(MorningRelationRow {
            calibration_id: cid,
            from_metric: from_m,
            to_metric: to_m,
            state,
            slope,
            intercept,
            residual,
            points,
            latest_observation_id,
            latest_observed_value,
            predicted_value,
        });
    }
    Ok(out)
}

fn load_morning_actions_summary(conn: &Connection) -> Result<MorningActionsSummary> {
    let mut summary = MorningActionsSummary::default();
    let mut stmt = conn
        .prepare(
            "SELECT id, goal, type, mode, state, outside_id, changed_at \
             FROM action WHERE canary = 0 ORDER BY changed_at DESC, id DESC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(MorningActionRow {
                id: r.get(0)?,
                goal: r.get(1)?,
                action_type: r.get(2)?,
                mode: r.get(3)?,
                state: r.get(4)?,
                outside_id: r.get(5)?,
                changed_at: r.get(6)?,
            })
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        let act = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        match act.state.as_str() {
            "staged" => summary.staged += 1,
            "approved" => summary.approved += 1,
            "sent" => summary.sent += 1,
            "handed" => summary.handed += 1,
            "done" => summary.done += 1,
            "refused" => summary.refused += 1,
            "unknown" => summary.unknown += 1,
            _ => {}
        }
        if summary.recent_actions.len() < 20 {
            summary.recent_actions.push(act);
        }
    }
    Ok(summary)
}

fn load_morning_canary_summary(
    conn: &Connection,
    events_path: &Path,
) -> Result<MorningCanarySummary> {
    let mut approved_canary_ids = BTreeSet::new();
    if events_path.exists() {
        if let Ok(raw) = fs::read_to_string(events_path) {
            for line in raw.lines() {
                let Ok(ev) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if ev.get("type").and_then(Value::as_str) == Some("action.changed") {
                    let data = ev.get("data").unwrap_or(&Value::Null);
                    let canary_approved = data
                        .get("canary_approved")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        || (data.get("canary").and_then(Value::as_bool) == Some(true)
                            && data.get("state").and_then(Value::as_str) == Some("approved"));
                    if canary_approved {
                        if let Some(id) = data.get("id").and_then(Value::as_str) {
                            approved_canary_ids.insert(id.to_string());
                        }
                    }
                }
            }
        }
    }

    let mut summary = MorningCanarySummary::default();
    let mut stmt = conn
        .prepare(
            "SELECT id, goal, state, approval, changed_at FROM action \
             WHERE canary = 1 ORDER BY changed_at DESC, id DESC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    for row in rows {
        let (aid, goal, state, approval, changed_at) =
            row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let owner_approved = approval.is_some() || approved_canary_ids.contains(&aid);
        summary.total_canaries += 1;
        if state == "refused" {
            summary.stopped_canaries += 1;
        }
        if owner_approved {
            summary.owner_approved_canaries += 1;
        }
        summary.records.push(MorningCanaryRow {
            action_id: aid,
            goal,
            state,
            owner_approved,
            changed_at,
        });
    }
    Ok(summary)
}

fn load_morning_strategist_summary(
    conn: &Connection,
    state_map: &BTreeMap<String, (Value, String)>,
    goals: &[GoalStatus],
) -> Result<Vec<MorningStrategistSummary>> {
    let total_debriefs: usize = conn
        .query_row("SELECT COUNT(1) FROM debrief", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as usize;
    let single_goal = goals.len() == 1;

    let mut out = Vec::new();
    for g in goals {
        let wakeups_total: usize = conn
            .query_row(
                "SELECT COUNT(1) FROM strategist_run WHERE goal = ?1",
                [&g.goal_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let talk_sessions: usize = conn
            .query_row(
                "SELECT COUNT(1) FROM strategist_run WHERE goal = ?1 AND trigger = 'talk'",
                [&g.goal_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let goal_debriefs: usize = conn
            .query_row(
                "SELECT COUNT(1) FROM debrief d \
                 JOIN leg l ON d.leg = l.id \
                 LEFT JOIN question q ON l.question = q.id \
                 WHERE q.goal = ?1",
                [&g.goal_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let debriefs_total = if goal_debriefs == 0 && single_goal {
            total_debriefs
        } else {
            goal_debriefs
        };

        let accepted_proposals: usize = conn
            .query_row(
                "SELECT COUNT(1) FROM proposal WHERE goal = ?1 AND state = 'accepted'",
                [&g.goal_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let rejected_proposals: usize = conn
            .query_row(
                "SELECT COUNT(1) FROM proposal WHERE goal = ?1 AND state = 'rejected'",
                [&g.goal_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;

        if !g.strategist_enabled
            && wakeups_total == 0
            && g.waiting_proposals == 0
            && accepted_proposals == 0
            && rejected_proposals == 0
            && debriefs_total == 0
        {
            continue;
        }

        let (latest_notebook_id, latest_notebook_hash) =
            match state_map.get(&format!("strategist_note:{}", g.goal_id)) {
                Some((v, _)) => (
                    v.get("id").and_then(Value::as_str).map(ToString::to_string),
                    v.get("notebook")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                ),
                None => (None, None),
            };

        out.push(MorningStrategistSummary {
            goal_id: g.goal_id.clone(),
            enabled: g.strategist_enabled,
            mode: g.strategist_mode.clone(),
            wakeups_total,
            talk_sessions,
            debriefs_total,
            latest_notebook_id,
            latest_notebook_hash,
            waiting_proposals: g.waiting_proposals,
            accepted_proposals,
            rejected_proposals,
            strategist_share_used: g.strategist_share_used,
            strategist_share_limit: g.strategist_share_limit,
            talk_minutes_week: g.owner_talk_minutes_week,
            debrief_minutes_week: g.owner_debrief_minutes_week,
        });
    }
    Ok(out)
}

fn compute_null_health(conn: &Connection, card: &CardStatus) -> Result<NullArmHealth> {
    let mut stmt = conn
        .prepare(
            "SELECT j.id FROM job j WHERE j.state = 'done' ORDER BY j.created_at DESC, j.id DESC LIMIT 10",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let job_ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let mut diffs = Vec::new();
    for jid in &job_ids {
        let mut tstmt = conn
            .prepare(
                "SELECT role, score FROM trial WHERE job = ?1 AND lead_in = 0 AND interrupted = 0 AND score IS NOT NULL",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let mut base_scores = Vec::new();
        let mut copy_scores = Vec::new();
        let rows = tstmt
            .query_map([jid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (role, sc) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if role == "base" {
                base_scores.push(sc);
            } else if role == "copy" {
                copy_scores.push(sc);
            }
        }
        if !base_scores.is_empty() && !copy_scores.is_empty() {
            let b = base_scores.iter().sum::<f64>() / base_scores.len() as f64;
            let c = copy_scores.iter().sum::<f64>() / copy_scores.len() as f64;
            diffs.push(c - b);
        }
    }

    let (recent_mean, recent_se) = if diffs.is_empty() {
        (None, None)
    } else {
        let n = diffs.len() as f64;
        let mean = diffs.iter().sum::<f64>() / n;
        let se = if diffs.len() >= 2 {
            let var = diffs.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / (n - 1.0);
            Some((var / n).sqrt())
        } else {
            None
        };
        (Some(mean), se)
    };

    Ok(NullArmHealth {
        copies_checked: diffs.len(),
        recent_mean,
        recent_se,
        frozen: card.frozen,
        freeze_reason: card.freeze_reason.clone(),
    })
}

fn extract_week_used(quota_json: &str) -> Option<f64> {
    let v: Value = serde_json::from_str(quota_json).ok()?;
    if let Some(arr) = v.as_array() {
        for item in arr {
            if item.get("window").and_then(Value::as_str) == Some("week") {
                return item
                    .get("used")
                    .or_else(|| item.get("used_fraction"))
                    .and_then(Value::as_f64);
            }
        }
        arr.first()
            .and_then(|i| i.get("used").or_else(|| i.get("used_fraction")))
            .and_then(Value::as_f64)
    } else {
        v.get("week")
            .and_then(|w| w.get("used").or(Some(w)))
            .and_then(Value::as_f64)
    }
}

/// Helper to read a file lock check path (used by tests).
#[allow(dead_code)]
fn _touch_check(_f: &File) {}

/// Extracts multi-slot pool entries (`slot:*`), routing rules (`routing_rule:*`), and fleet
/// concurrency ceiling (`fleet:config`) strictly read-only from the ledger's `state` table
/// (populated by `control.changed` events) and enriches slots with the latest quota sample.
fn load_slots_and_routing(
    state_map: &BTreeMap<String, (Value, String)>,
    quota: &[QuotaWindowStatus],
) -> (Vec<SlotStatusView>, Vec<RoutingRuleStatusView>, Option<u32>) {
    let mut slots = Vec::new();
    let mut routing_rules = Vec::new();
    let mut fleet_max_legs: Option<u32> = None;

    for (k, (v, _)) in state_map {
        if let Some(key_slot_id) = k.strip_prefix("slot:") {
            let obj = v
                .get("slot")
                .or_else(|| v.get("value"))
                .filter(|x| x.is_object())
                .unwrap_or(v);
            if is_tombstone_entry(v, obj, "vendor") {
                continue;
            }
            let slot_id = obj
                .get("slot_id")
                .and_then(Value::as_str)
                .unwrap_or(key_slot_id)
                .to_string();
            let vendor = obj
                .get("vendor")
                .and_then(Value::as_str)
                .unwrap_or_else(|| slot_id.split(':').next().unwrap_or("unknown"))
                .to_string();
            let family = obj
                .get("family")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| default_family_for_vendor(&vendor).to_string());
            let model = obj
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let share_pct = obj
                .get("share_pct")
                .and_then(Value::as_f64)
                .filter(|f| f.is_finite())
                .unwrap_or(85.0);
            let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let max_concurrent = obj
                .get("max_concurrent")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(1);

            let matched_quota = select_quota_for_slot(quota, &slot_id, &vendor);
            let used_fraction = obj
                .get("used_fraction")
                .or_else(|| obj.get("used"))
                .and_then(Value::as_f64)
                .filter(|f| f.is_finite())
                .or_else(|| matched_quota.map(|q| q.used));
            let resets_at = obj
                .get("resets_at")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| matched_quota.and_then(|q| q.resets_at.clone()));

            slots.push(SlotStatusView {
                slot_id,
                vendor,
                family,
                model,
                share_pct,
                enabled,
                max_concurrent,
                used_fraction,
                resets_at,
            });
        } else if let Some(key_rule_id) = k.strip_prefix("routing_rule:") {
            let obj = v
                .get("rule")
                .or_else(|| v.get("value"))
                .filter(|x| x.is_object())
                .unwrap_or(v);
            if is_tombstone_entry(v, obj, "question_kind") {
                continue;
            }
            let rule_id = obj
                .get("rule_id")
                .and_then(Value::as_str)
                .unwrap_or(key_rule_id)
                .to_string();
            let goal = obj
                .get("goal")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let question_kind = obj
                .get("question_kind")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("*")
                .to_string();
            let tag = obj
                .get("tag")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let target = format_routing_rule_target(obj);
            let fallback = obj
                .get("fallback")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "auto".to_string());
            let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);

            routing_rules.push(RoutingRuleStatusView {
                rule_id,
                goal,
                question_kind,
                tag,
                target,
                fallback,
                enabled,
            });
        } else if k == "fleet:config" {
            let obj = v
                .get("config")
                .or_else(|| v.get("value"))
                .filter(|x| x.is_object())
                .unwrap_or(v);
            fleet_max_legs = obj
                .get("max_total_legs")
                .or_else(|| obj.get("fleet_max_legs"))
                .or_else(|| obj.get("max_legs"))
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok());
        }
    }

    (slots, routing_rules, fleet_max_legs)
}

fn is_tombstone_entry(outer: &Value, inner: &Value, required_field: &str) -> bool {
    if outer.get("removed").and_then(Value::as_bool) == Some(true)
        || outer.get("deleted").and_then(Value::as_bool) == Some(true)
        || inner.get("removed").and_then(Value::as_bool) == Some(true)
        || inner.get("deleted").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    outer.get("active").and_then(Value::as_bool) == Some(false)
        && inner.get(required_field).is_none()
        && inner.get("enabled").is_none()
}

fn default_family_for_vendor(vendor: &str) -> &str {
    match vendor {
        "claude" => "claude",
        "codex" => "gpt",
        "agy" => "gemini",
        other => other,
    }
}

fn select_quota_for_slot<'a>(
    quota: &'a [QuotaWindowStatus],
    slot_id: &str,
    vendor: &str,
) -> Option<&'a QuotaWindowStatus> {
    let pick_best = |provider_key: &str| -> Option<&'a QuotaWindowStatus> {
        let matches: Vec<&'a QuotaWindowStatus> = quota
            .iter()
            .filter(|q| q.provider == provider_key)
            .collect();
        if matches.is_empty() {
            return None;
        }
        matches
            .iter()
            .copied()
            .find(|q| matches!(q.window.as_str(), "week" | "seven_day" | "7d"))
            .or_else(|| matches.into_iter().max_by(|a, b| a.used.total_cmp(&b.used)))
    };
    pick_best(slot_id).or_else(|| pick_best(vendor))
}

fn format_routing_rule_target(obj: &Value) -> String {
    if let Some(t) = obj
        .get("target")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return t.to_string();
    }
    let mut parts = Vec::new();
    if let Some(s) = obj
        .get("preferred_slot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("slot:{s}"));
    }
    if let Some(f) = obj
        .get("preferred_family")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("family:{f}"));
    }
    if let Some(m) = obj
        .get("preferred_model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("model:{m}"));
    }
    if parts.is_empty() {
        "auto".to_string()
    } else {
        parts.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn status_view_reads_slots_routing_rules_and_fleet_config_readonly() {
        let tmp = TempDir::new().unwrap();
        let now = Utc::now();
        {
            let mut ledger = Ledger::open(tmp.path()).unwrap();
            ledger
                .append(
                    "quota.sampled",
                    "runner",
                    json!({
                        "provider": "claude:1",
                        "window": "week",
                        "used": 0.25,
                        "resets_at": "2027-01-17T00:00:00Z",
                        "source": "status line",
                        "usable_for_planning": true
                    }),
                )
                .unwrap();
            ledger
                .append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "slot:claude:1",
                        "slot_id": "claude:1",
                        "vendor": "claude",
                        "family": "claude",
                        "model": "claude-opus-4",
                        "share_pct": 80.0,
                        "enabled": true,
                        "max_concurrent": 2
                    }),
                )
                .unwrap();
            ledger
                .append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "slot:codex:removed",
                        "removed": true
                    }),
                )
                .unwrap();
            ledger
                .append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "routing_rule:r1",
                        "rule_id": "r1",
                        "goal": "g1",
                        "question_kind": "build",
                        "tag": "hard",
                        "preferred_slot": "claude:1",
                        "fallback": "auto",
                        "enabled": true
                    }),
                )
                .unwrap();
            ledger
                .append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "fleet:config",
                        "max_total_legs": 4,
                        "auto_balance": true
                    }),
                )
                .unwrap();
        }

        let view = read_status_view(tmp.path(), now).unwrap();
        assert_eq!(view.fleet_max_legs, Some(4));
        assert_eq!(view.slots.len(), 1);
        assert_eq!(view.slots[0].slot_id, "claude:1");
        assert_eq!(view.slots[0].vendor, "claude");
        assert_eq!(view.slots[0].family, "claude");
        assert_eq!(view.slots[0].model.as_deref(), Some("claude-opus-4"));
        assert!((view.slots[0].share_pct - 80.0).abs() < 1e-9);
        assert!(view.slots[0].enabled);
        assert_eq!(view.slots[0].max_concurrent, 2);
        assert_eq!(view.slots[0].used_fraction, Some(0.25));
        assert_eq!(
            view.slots[0].resets_at.as_deref(),
            Some("2027-01-17T00:00:00Z")
        );

        assert_eq!(view.routing_rules.len(), 1);
        assert_eq!(view.routing_rules[0].rule_id, "r1");
        assert_eq!(view.routing_rules[0].goal.as_deref(), Some("g1"));
        assert_eq!(view.routing_rules[0].question_kind, "build");
        assert_eq!(view.routing_rules[0].tag.as_deref(), Some("hard"));
        assert_eq!(view.routing_rules[0].target, "slot:claude:1");
        assert_eq!(view.routing_rules[0].fallback, "auto");
        assert!(view.routing_rules[0].enabled);

        let screen = format_status_one_screen(&view);
        assert!(screen.contains("Subscription Slots & Routing:"));
        assert!(screen.contains("fleet_max_legs=4"));
        assert!(screen.contains("slot claude:1 [enabled]"));
        assert!(screen.contains("share=80.0%"));
        assert!(screen.contains("used=25.0%"));
        assert!(screen.contains(
            "rule r1 [enabled] kind=build goal=g1 tag=hard -> slot:claude:1 (fallback=auto)"
        ));

        // Backward-compatibility: serde JSON without new fields deserializes cleanly.
        let mut val = serde_json::to_value(&view).unwrap();
        let map = val.as_object_mut().unwrap();
        map.remove("slots");
        map.remove("routing_rules");
        map.remove("fleet_max_legs");
        let compat: StatusView = serde_json::from_value(val).unwrap();
        assert!(compat.slots.is_empty());
        assert!(compat.routing_rules.is_empty());
        assert_eq!(compat.fleet_max_legs, None);
    }
}
