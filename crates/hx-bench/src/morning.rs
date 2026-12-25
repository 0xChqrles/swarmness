//! Read-only owner status view, private Markdown morning view generator, lease duration parser,
//! and M1-T05 recorded-night ledger verifier (`docs/spec/09-owner-controls.md` §3, §7, §8; M1-13, M1-T05).
//!
//! All status and morning queries read the ledger's derived view without mutating `events.jsonl`
//! and work whether the supervisor is running or stopped.

use crate::alerts::read_latest_heartbeat_timestamp;
use crate::common::{BenchError, Result};
use chrono::{DateTime, Duration, Utc};
use fs2::FileExt;
use hx_adapters::quota::{evaluate_window_pace, WindowSample, DEFAULT_BURST_B, DEFAULT_RESERVE_Q};
use hx_core::{sha256_hex, Ledger};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

/// Checks non-destructively whether another live supervisor currently holds
/// `$HX_HOME/supervisor.lockfile`.
pub fn is_supervisor_running(home_dir: &Path) -> bool {
    let lock_path = home_dir.join("supervisor.lockfile");
    if !lock_path.exists() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.unlock();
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

/// Opens the ledger's SQLite view strictly read-only after checking it matches `events.jsonl`.
///
/// If the view is missing or behind `events.jsonl` and no supervisor holds the lockfile, rebuilds
/// the view cleanly via `Ledger::open` before reopening read-only (`09-owner-controls.md` §3).
fn open_verified_readonly_conn(home_dir: &Path) -> Result<Connection> {
    let ledger_dir = home_dir.join("ledger");
    let events_path = ledger_dir.join("events.jsonl");
    let view_path = ledger_dir.join("view.sqlite");

    let needs_open = if !view_path.exists() {
        true
    } else {
        !readonly_view_matches_log(&events_path, &view_path)?
    };

    if needs_open {
        if is_supervisor_running(home_dir) {
            // If a live supervisor is mid-write, tolerate slight catchup only if view is readable;
            // if view doesn't exist at all, error cleanly.
            if !view_path.exists() {
                return Err(BenchError::InvalidJob(
                    "ledger view does not exist while supervisor holds lock".to_string(),
                ));
            }
        } else {
            // Safe to open & rebuild view since no supervisor is running.
            let ledger = Ledger::open(home_dir)?;
            if !ledger.verify()? {
                return Err(BenchError::InvalidJob(
                    "ledger view does not match event log and could not be verified".to_string(),
                ));
            }
        }
    }

    let conn = Connection::open_with_flags(
        &view_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(conn)
}

fn readonly_view_matches_log(events_path: &Path, view_path: &Path) -> Result<bool> {
    let Ok(conn) = Connection::open_with_flags(
        view_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Ok(false);
    };
    let meta_seq: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'last_seq'", [], |r| {
            r.get(0)
        })
        .optional()
        .unwrap_or(None);
    let meta_hash: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'last_line_hash'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);

    if !events_path.exists() {
        return Ok(meta_seq.as_deref() == Some("0"));
    }
    let raw = fs::read(events_path)?;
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
    pub needs_decision: Vec<NeedsDecisionItem>,
}

/// Builds a complete read-only `StatusView` from `$HX_HOME/ledger/` alone.
pub fn read_status_view(home_dir: &Path, now: DateTime<Utc>) -> Result<StatusView> {
    let conn = open_verified_readonly_conn(home_dir)?;
    let events_path = home_dir.join("ledger").join("events.jsonl");

    let supervisor_running = is_supervisor_running(home_dir);
    let stop_file_present = home_dir.join("STOP").exists();
    let last_heartbeat = read_latest_heartbeat_timestamp(&events_path)?.map(|dt| dt.to_rfc3339());

    let state_map = load_state_table(&conn)?;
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

    // Open pools sorted by measured size descending
    let mut open_pools = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT c.id, COALESCE(c.pool, c.removed, 'unspecified'), c.value, c.se, c.stale, c.base, \
                        (SELECT q.id FROM question q WHERE (q.price = c.id OR q.pool = c.pool) AND q.state <> 'closed' LIMIT 1) \
                 FROM claim c \
                 WHERE c.kind = 'price' AND c.withdrawn = 0 \
                 ORDER BY c.stale ASC, c.value DESC, c.id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(OpenPoolStatus {
                    claim_id: r.get(0)?,
                    pool: r.get(1)?,
                    value: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
                    se: r.get(3)?,
                    stale: r.get::<_, i64>(4)? != 0,
                    base: r.get(5)?,
                    question_id: r.get(6)?,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            open_pools.push(r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    // Card metrics
    let card = load_card_status(&conn, &state_map)?;

    // Quota per provider/window
    let quota = load_quota_status(&conn, &state_map, now)?;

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

    // Needs a decision (09-owner-controls.md §7)
    let needs_decision = collect_needs_decision(
        &conn,
        &events_path,
        &card,
        &quarantined_providers,
        &disabled_providers,
        lease_remaining_secs,
        open_questions,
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
        let short_commit = &c.commit_hash[..c.commit_hash.len().min(12)];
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

    // 7. Needs a decision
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
    pub markdown: String,
}

/// Builds the private Markdown morning view from the ledger alone (`09-owner-controls.md` §8).
/// Every reported number carries its ledger record ID (`[id]`).
pub fn build_morning_view(home_dir: &Path, now: DateTime<Utc>) -> Result<MorningView> {
    let status = read_status_view(home_dir, now)?;
    let conn = open_verified_readonly_conn(home_dir)?;
    let events_path = home_dir.join("ledger").join("events.jsonl");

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
    let null_health = compute_null_health(&conn, &status.card)?;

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

    let _ = events_path;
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
        markdown: String::new(),
    };
    mv.markdown = render_morning_markdown(&mv);
    Ok(mv)
}

/// Writes the morning Markdown file to `$HX_HOME/morning/YYYY-MM-DD.md` and returns its path.
pub fn write_morning_view_file(home_dir: &Path, view: &MorningView) -> Result<PathBuf> {
    let dir = home_dir.join("morning");
    fs::create_dir_all(&dir)?;
    let date_prefix = &view.generated_at[..view.generated_at.len().min(10)];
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
        if k.starts_with("freeze:") && v.get("frozen").and_then(Value::as_bool).unwrap_or(false) {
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

fn collect_needs_decision(
    conn: &Connection,
    events_path: &Path,
    card: &CardStatus,
    quarantined_providers: &[String],
    disabled_providers: &[String],
    lease_remaining_secs: Option<i64>,
    open_questions: usize,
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

    Ok(items)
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
