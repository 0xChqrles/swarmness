//! Supervisor loop, single-instance lockfile, owner control channel, question admission,
//! leg lifecycle, parking, relay handoff, failure classes, host faults, and clean shutdown
//! (`docs/spec/01-architecture.md` §4, §8, §9; `docs/spec/05-work-lifecycle.md`;
//! `docs/spec/07-quota.md` §8; `docs/spec/09-owner-controls.md`; M1-01, M1-06).

use crate::alerts::{
    emit_heartbeat, AlertCode, AlertDispatcher, AlertSink, HeartbeatCounts, HeartbeatWatcherConfig,
};
use crate::bench::{BenchService, MeasureRequest, SeriesRecord};
use crate::common::{
    atomic_write_bytes, atomic_write_json, BenchError, BuildUse, JobState, Result,
};
use crate::eval_agent::{DeviceProbe, DeviceState, EvalAgent, EvalJobStatus, FileDeviceProbe};
use crate::filedrop::{
    generate_request_id, update_request_answer, CheckHookOutcome, FileDropAnswer, FileDropHooks,
    FileDropProcessor, FileDropRequest, LegFileDropContext, MeasureHookOutcome,
};
use crate::host_faults::{
    ClockJumpConfig, DiskSpaceProbe, DiskWatermarkConfig, DiskWatermarkManager, HostClock,
    HostFaultCoordinator, NetworkProbe, NetworkState,
};
use crate::judge_suite::verify_issue_reproducible;
use crate::keeper_loop::KeeperLoop;
use crate::morning::is_supervisor_running;
use crate::owner_decisions::{apply_owner_decision, OwnerDecision};
use crate::scheduler::{
    questions_refused_by_goal, ConflictingPiecePair, FleetSizingDecision, FleetSizingInput,
    ProviderSlot, SchedulePassInput, ScheduledAssignment, Scheduler, SchedulerConfig,
};
use crate::stacks::{
    sync_bench_state, verify_question_price_not_stale, BaseChangeReport, LiftPortOutcome,
    LiftPortRequest, NewPublicBaseSpec, StackManager, PRICE_IS_STALE,
};
use crate::watcher::{OfficialClient, PollOutcome, PublicWatcher};
use crate::worker_zone::{
    create_leg_clone, is_process_group_alive, snapshot_and_commit, write_inbox_file, SnapshotCause,
    SnapshotOutcome, WorkerZoneLayout,
};
use chrono::{DateTime, Duration, Timelike, Utc};
use fs2::FileExt;
use hx_adapters::adapter::{stop_process_group, Adapter, ClassifyContext};
use hx_adapters::clock::Clock;
use hx_adapters::quota::{
    CloseReason, ProviderRuntime, ProviderState, QuotaPacer, QuotaPacerConfig, StartCheckInput,
};
use hx_adapters::types::{
    Clearance, EndClass, LegCeilings, LegStartSpec, PreflightRefusalReason, ProviderKind,
    QuotaProbeRow, SessionHandle, StopReason,
};
use hx_core::{
    change_record_class, check_and_file_reopens, compile_brief, compute_vendor_clearance,
    goal_for_new_question, goal_for_work, lift_embargo_on_question_closed, lift_embargo_on_verdict,
    question_of_record, reopen_context_for_question, validate_result_json, BoardEntry, BriefMode,
    BriefRequest, DispatchGate, HandoffContext, Ledger, PrivacyClass, WorkGoal,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

/// Default hard ceiling for one leg: 90 minutes of active agent time (D15, parked time excluded).
pub const DEFAULT_LEG_CEILING_SECS: i64 = 90 * 60;

/// Default grace period after a decisive verdict before stopping a running leg (4 min <= 5 min, M1-T02a).
pub const DEFAULT_VERDICT_STOP_GRACE_SECS: i64 = 4 * 60;

/// Default silence timeout before marking an active (non-parked) leg `HUNG` (15 minutes).
pub const DEFAULT_HUNG_TIMEOUT_SECS: i64 = 15 * 60;

/// Interval for automatic background snapshots of a running leg (10 minutes, `01-architecture.md` §6).
pub const DEFAULT_AUTO_SNAPSHOT_SECS: i64 = 10 * 60;

/// Idle quota probe interval (30 minutes, `07-quota.md` §2.2).
pub const DEFAULT_IDLE_PROBE_SECS: i64 = 30 * 60;

/// Evaluator foreign-holder duration before alerting (`evaluator_held`, 60 minutes, M1-T01o).
pub const DEFAULT_EVALUATOR_HELD_ALERT_SECS: i64 = 60 * 60;

/// Grace period for polite SIGTERM before SIGKILL during `hx stop` (`01-architecture.md` §9).
pub const DEFAULT_STOP_SIGTERM_GRACE_MS: u64 = 1_000;

// ---------------------------------------------------------------------------
// Single-instance exclusive lock (`$HX_HOME/supervisor.lockfile`)
// ---------------------------------------------------------------------------

/// Exclusive lock on `$HX_HOME/supervisor.lockfile` (`01-architecture.md` §4.1 & §8 step 1).
/// A second supervisor instance fails immediately with `BenchError::SupervisorAlreadyRunning` (exit 3).
pub struct SupervisorLock {
    file: File,
    path: PathBuf,
}

/// Closing the file is not enough: a program that another thread is starting right now has it too,
/// for a moment, and the lock with it.
impl Drop for SupervisorLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

impl SupervisorLock {
    pub fn acquire(home_dir: &Path) -> Result<Self> {
        fs::create_dir_all(home_dir)?;
        let path = home_dir.join("supervisor.lockfile");
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        file.try_lock_exclusive()
            .map_err(|_| BenchError::SupervisorAlreadyRunning)?;
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.sync_all();
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

// ---------------------------------------------------------------------------
// Owner Control Channel (`$HX_HOME/control/outbox|inbox/`, Spec 01 §4.2, Spec 09 §2-5)
// ---------------------------------------------------------------------------

/// Owner control command delivered via `$HX_HOME/control/outbox/` or applied directly when offline.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum OwnerCommand {
    Lease {
        /// `None` when turning lease off (`off: true`).
        duration_secs: Option<i64>,
        off: bool,
    },
    Pause {
        provider: Option<String>,
    },
    Resume {
        provider: Option<String>,
    },
    Drain,
    Stop,
    /// Stops the keeper of a goal, and nothing else, until the owner writes.
    Interrupt,
    Ask {
        kind: String,
        statement: String,
        pool: Option<String>,
        target: Option<f64>,
        class: String,
        #[serde(default)]
        reopen_closure: Option<String>,
        #[serde(default)]
        goal: Option<String>,
    },
    Pin {
        question_id: String,
        off: bool,
    },
    Drop {
        question_id: String,
        reason: String,
    },
    Reopen {
        target_id: String,
        reason: String,
    },
    Class {
        record_id: String,
        new_class: String,
        #[serde(default)]
        to_family: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    /// A proposal, an approval, a rating, or a setting of the strategist, a slot or the fleet.
    Decide {
        decision: OwnerDecision,
    },
}

/// Envelope written to `$HX_HOME/control/outbox/<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlRequest {
    pub v: u32,
    pub id: String,
    pub command: OwnerCommand,
    /// When the owner stops waiting, by the host's own clock on both sides: neither the `now` of
    /// a caller nor the clock given to a supervisor counts here. `None` never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Envelope written to `$HX_HOME/control/inbox/<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlResponse {
    pub v: u32,
    pub id: String,
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ControlResponse {
    fn refused(id: &str, message: &str) -> Self {
        Self {
            v: 1,
            id: id.to_string(),
            ok: false,
            message: message.to_string(),
            data: None,
        }
    }
}

/// The most bytes of a leg's note that a closure carries, and with it every later brief.
const MAX_NOTE_IN_CLOSURE: usize = 600;

/// How long an owner who gave up still waits for the answer to a request already taken up.
const TAKEN_UP_WAIT: StdDuration = StdDuration::from_secs(5);

/// Sends an owner control command:
/// - For `Stop`, ALWAYS writes `$HX_HOME/STOP` first so it holds even if supervisor is unreachable.
/// - If a live supervisor holds `supervisor.lockfile`, asks it through `control/`. Without an
///   answer within `timeout` the request is withdrawn, unless it is `Stop`, and the error is
///   [`BenchError::SupervisorSilent`]. When it was already taken up the error is
///   [`BenchError::ResultUnknown`].
/// - If no supervisor is running, acquires `supervisor.lockfile` briefly and applies the owner
///   event directly to the ledger (preserving D1 single-writer invariant).
pub fn send_owner_command(
    home_dir: &Path,
    command: OwnerCommand,
    now: DateTime<Utc>,
    timeout: StdDuration,
) -> Result<ControlResponse> {
    fs::create_dir_all(home_dir)?;

    if matches!(command, OwnerCommand::Stop) {
        write_stop_file(home_dir)?;
    }

    if is_supervisor_running(home_dir) {
        return ask_supervisor(home_dir, command, timeout);
    }

    // Supervisor is down: briefly acquire single-writer lock and apply directly to Ledger.
    let _lock = SupervisorLock::acquire(home_dir)?;
    let mut ledger = Ledger::open(home_dir)?;
    let id = generate_request_id();
    apply_owner_command(home_dir, &mut ledger, &id, &command, now)
}

fn ask_supervisor(
    home_dir: &Path,
    command: OwnerCommand,
    timeout: StdDuration,
) -> Result<ControlResponse> {
    let control = home_dir.join("control");
    let id = generate_request_id();
    let request_path = control.join("outbox").join(format!("{id}.json"));
    let answer_path = control.join("inbox").join(format!("{id}.json"));
    let is_stop = matches!(command, OwnerCommand::Stop);
    let request = ControlRequest {
        v: 1,
        id,
        command,
        expires_at: Duration::from_std(timeout)
            .ok()
            .and_then(|wait| Utc::now().checked_add_signed(wait))
            .filter(|_| !is_stop),
    };
    atomic_write_bytes(&request_path, &serde_json::to_vec(&request)?)?;

    if let Some(answer) = wait_for_answer(&answer_path, timeout) {
        return Ok(answer);
    }
    let silence = if is_stop {
        "STOP is in place and no new leg starts, but the supervisor has not answered: \
         running legs may not have ended yet"
    } else if withdraw(&request_path) {
        "the supervisor did not answer: the request was withdrawn, nothing was recorded"
    } else if let Some(answer) = wait_for_answer(&answer_path, TAKEN_UP_WAIT) {
        return Ok(answer);
    } else {
        let unknown = "the supervisor took the request up and has not answered: its result is not \
                       known yet, look at the ledger before asking again";
        return Err(BenchError::ResultUnknown(unknown.to_string()));
    };
    Err(BenchError::SupervisorSilent(silence.to_string()))
}

/// Takes a request back. `false`: its reader was first. Both rename, because one name can leave a
/// folder only once; a removal that meets the rename of the reader can succeed too (seen on APFS).
pub(crate) fn withdraw(request: &Path) -> bool {
    let withdrawn = request.with_extension("withdrawn");
    let is_ours = fs::rename(request, &withdrawn).is_ok();
    if is_ours {
        let _ = fs::remove_file(withdrawn);
    }
    is_ours
}

fn wait_for_answer(answer_path: &Path, wait: StdDuration) -> Option<ControlResponse> {
    let start = Instant::now();
    loop {
        let answer = fs::read(answer_path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok());
        if answer.is_some() || start.elapsed() >= wait {
            return answer;
        }
        std::thread::sleep(StdDuration::from_millis(25));
    }
}

/// Creates `$HX_HOME/STOP` atomically.
pub fn write_stop_file(home_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(home_dir)?;
    let path = home_dir.join("STOP");
    atomic_write_bytes(&path, b"stop\n")?;
    Ok(path)
}

/// Removes `$HX_HOME/STOP` if present.
pub fn remove_stop_file(home_dir: &Path) -> Result<bool> {
    let path = home_dir.join("STOP");
    if path.exists() {
        fs::remove_file(&path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Applies one owner command to `ledger` (used both by `Supervisor` and offline `hx` commands).
pub fn apply_owner_command(
    home_dir: &Path,
    ledger: &mut Ledger,
    req_id: &str,
    cmd: &OwnerCommand,
    now: DateTime<Utc>,
) -> Result<ControlResponse> {
    match cmd {
        OwnerCommand::Decide { decision } => {
            let answer = apply_owner_decision(ledger, decision, now);
            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: answer.is_ok(),
                message: answer.unwrap_or_else(|refusal| refusal),
                data: None,
            })
        }

        OwnerCommand::Lease { duration_secs, off } => {
            if *off {
                ledger.append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "lease",
                        "active": false,
                        "until": Value::Null,
                    }),
                )?;
                Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: "lease cleared".to_string(),
                    data: Some(json!({"active": false})),
                })
            } else {
                let secs = duration_secs.unwrap_or(0);
                if secs <= 0 {
                    return Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: false,
                        message: "lease duration must be positive".to_string(),
                        data: None,
                    });
                }
                let until = Duration::try_seconds(secs).and_then(|d| now.checked_add_signed(d));
                let Some(until) = until else {
                    return Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: false,
                        message: "the lease is too long".to_string(),
                        data: None,
                    });
                };
                let until_str = until.to_rfc3339();
                ledger.append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "lease",
                        "active": true,
                        "until": until_str,
                        "duration_secs": secs,
                    }),
                )?;
                Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: format!("lease active until {until_str}"),
                    data: Some(json!({"active": true, "until": until_str})),
                })
            }
        }

        OwnerCommand::Pause { provider } => {
            let mut data = json!({
                "control": "pause",
                "active": true,
            });
            if let Some(ref p) = provider {
                data["provider"] = json!(p);
            }
            ledger.append("control.changed", "owner", data)?;
            let msg = match provider {
                Some(p) => format!("paused provider {p}"),
                None => "paused dispatch of new legs".to_string(),
            };
            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: true,
                message: msg,
                data: None,
            })
        }

        OwnerCommand::Resume { provider } => {
            if let Some(ref p) = provider {
                ledger.append(
                    "control.changed",
                    "owner",
                    json!({
                        "control": "pause",
                        "active": false,
                        "provider": p,
                    }),
                )?;
                Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: format!("resumed provider {p}"),
                    data: None,
                })
            } else {
                let removed_stop = remove_stop_file(home_dir)?;
                ledger.append(
                    "control.changed",
                    "owner",
                    json!({"control": "pause", "active": false}),
                )?;
                ledger.append(
                    "control.changed",
                    "owner",
                    json!({"control": "drain", "active": false}),
                )?;
                ledger.append(
                    "control.changed",
                    "owner",
                    json!({"control": "stop", "active": false}),
                )?;
                let msg = if removed_stop {
                    "resumed (STOP file removed, pause/drain cleared)".to_string()
                } else {
                    "resumed (pause/drain cleared)".to_string()
                };
                Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: msg,
                    data: Some(json!({"removed_stop": removed_stop})),
                })
            }
        }

        OwnerCommand::Drain => {
            ledger.append(
                "control.changed",
                "owner",
                json!({"control": "drain", "active": true}),
            )?;
            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: true,
                message: "draining: no new legs will start; running legs and jobs will finish"
                    .to_string(),
                data: None,
            })
        }

        // Only a supervisor has a keeper at work, and it does this itself.
        OwnerCommand::Interrupt => Ok(ControlResponse {
            v: 1,
            id: req_id.to_string(),
            ok: true,
            message: "the keeper is not at work".to_string(),
            data: None,
        }),

        OwnerCommand::Stop => {
            write_stop_file(home_dir)?;
            ledger.append(
                "control.changed",
                "owner",
                json!({"control": "stop", "active": true}),
            )?;
            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: true,
                message: "STOP file written and stop recorded".to_string(),
                data: None,
            })
        }

        OwnerCommand::Ask {
            kind,
            statement,
            pool,
            target,
            class,
            reopen_closure,
            goal,
        } => {
            // No goal named: the only open one, else none in a ledger without open goals.
            let goal = match (goal, goal_for_work(ledger, None)?) {
                (Some(goal), _) => Some(goal.clone()),
                (None, WorkGoal::One(goal)) => Some(goal),
                (None, WorkGoal::None) => None,
                (None, WorkGoal::Several(open)) => {
                    return Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: false,
                        message: format!(
                            "several goals are open ({}); add --goal",
                            open.join(", ")
                        ),
                        data: Some(json!({"reason": "several_goals", "goals": open})),
                    });
                }
            };
            match admit_question_for_goal(
                ledger,
                kind,
                statement,
                pool.as_deref(),
                *target,
                class,
                reopen_closure.as_deref(),
                goal.as_deref(),
            )? {
                Ok(qid) => Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: match &goal {
                        Some(goal) => format!("question {qid} filed for goal {goal}"),
                        None => format!("created question {qid}"),
                    },
                    data: Some(json!({"id": qid, "goal": goal})),
                }),
                Err((reason, blocker)) if reason == "goal" => Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: false,
                    message: blocker,
                    data: Some(json!({"reason": reason})),
                }),
                Err((reason, blocker)) => Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: false,
                    message: format!("refused ({reason}): blocked by {blocker}"),
                    data: Some(json!({"reason": reason, "blocker": blocker})),
                }),
            }
        }

        OwnerCommand::Pin { question_id, off } => {
            let exists: i64 = ledger
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM question WHERE id = ?1)",
                    [question_id],
                    |r| r.get(0),
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if exists == 0 {
                return Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: false,
                    message: format!("unknown question '{question_id}'"),
                    data: None,
                });
            }
            ledger.append(
                "question.changed",
                "owner",
                json!({
                    "id": question_id,
                    "pinned": !off,
                }),
            )?;
            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: true,
                message: if *off {
                    format!("unpinned {question_id}")
                } else {
                    format!("pinned {question_id}")
                },
                data: Some(json!({"id": question_id, "pinned": !off})),
            })
        }

        OwnerCommand::Drop {
            question_id,
            reason,
        } => {
            let state: Option<String> = ledger
                .connection()
                .query_row(
                    "SELECT state FROM question WHERE id = ?1",
                    [question_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let Some(st) = state else {
                return Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: false,
                    message: format!("unknown question '{question_id}'"),
                    data: None,
                });
            };
            if st == "closed" {
                return Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: false,
                    message: format!("question '{question_id}' is already closed"),
                    data: None,
                });
            }
            // D9 & D13: `hx drop` writes NO closure claim!
            ledger.append(
                "question.changed",
                "owner",
                json!({
                    "id": question_id,
                    "state": "closed",
                    "answer": "dropped",
                    "reason": format!("owner: {reason}"),
                }),
            )?;
            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: true,
                message: format!("dropped question {question_id} (no closure claim written)"),
                data: Some(json!({"id": question_id, "state": "closed"})),
            })
        }

        OwnerCommand::Reopen { target_id, reason } => {
            // Check if target_id is a question first.
            let q_state: Option<String> = ledger
                .connection()
                .query_row(
                    "SELECT state FROM question WHERE id = ?1",
                    [target_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

            if let Some(st) = q_state {
                if st != "closed" && st != "blocked" {
                    return Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: false,
                        message: format!(
                            "question '{target_id}' is in state '{st}' (only closed or blocked can be reopened)"
                        ),
                        data: None,
                    });
                }
                ledger.append(
                    "question.changed",
                    "owner",
                    json!({
                        "id": target_id,
                        "state": "open",
                        "failures": 0,
                        "reason": format!("owner: {reason}"),
                    }),
                )?;
                return Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: format!("reopened question {target_id}"),
                    data: Some(json!({"id": target_id, "state": "open"})),
                });
            }

            // Otherwise check if target_id is a closure claim (`09-owner-controls.md` §3).
            type ClosureRow = (String, Option<String>, Option<String>, String);
            let closure_row: Option<ClosureRow> = ledger
                .connection()
                .query_row(
                    "SELECT kind, pool, base, class FROM claim WHERE id = ?1",
                    [target_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

            if let Some((kind, pool, base, class)) = closure_row {
                if kind != "closure" {
                    return Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: false,
                        message: format!("claim '{target_id}' has kind '{kind}', not 'closure'"),
                        data: None,
                    });
                }
                let qid = ledger.next_id("q")?;
                let latest_base = ledger.latest_base()?.map(|b| b.0).or(base);
                // The owner's words alone: the brief shows the form, which an agent may have written.
                let stmt = format!("Reopen closure {target_id}: {reason}");
                let mut q_ev = json!({
                    "id": qid,
                    "kind": "build",
                    "statement": stmt,
                    "class": class,
                    "origin": "owner",
                    "card_allowance": 3,
                    "state": "open",
                    "sources": [target_id],
                });
                if let Some(p) = pool {
                    q_ev["pool"] = json!(p);
                }
                if let Some(b) = latest_base {
                    q_ev["base"] = json!(b);
                }
                let parent = question_of_record(ledger, target_id)?;
                if let Some(goal) = goal_for_new_question(ledger, parent.as_deref())? {
                    q_ev["goal"] = json!(goal);
                }
                ledger.append("question.created", "owner", q_ev)?;
                // Closure keeps its text and gets `reopened_by` so it no longer blocks (Spec 05 §7.2).
                ledger.append(
                    "claim.changed",
                    "owner",
                    json!({
                        "id": target_id,
                        "reopened_by": qid,
                    }),
                )?;
                return Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: true,
                    message: format!("reopened closure {target_id} as build question {qid}"),
                    data: Some(json!({"question": qid, "closure": target_id})),
                });
            }

            Ok(ControlResponse {
                v: 1,
                id: req_id.to_string(),
                ok: false,
                message: format!("unknown question or closure '{target_id}'"),
                data: None,
            })
        }

        OwnerCommand::Class {
            record_id,
            new_class,
            to_family,
            reason,
        } => {
            let parsed_class = match PrivacyClass::parse(new_class) {
                Ok(c) => c,
                Err(e) => {
                    return Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: false,
                        message: e.to_string(),
                        data: None,
                    });
                }
            };
            match change_record_class(
                ledger,
                record_id,
                parsed_class,
                to_family.as_deref(),
                reason.as_deref(),
            ) {
                Ok(res) => {
                    let msg = if !res.changed {
                        format!(
                            "record {} unchanged (class '{}'{})",
                            res.record_id,
                            res.to.as_str(),
                            res.sealed_to
                                .as_deref()
                                .map(|f| format!(", sealed_to '{f}'"))
                                .unwrap_or_default()
                        )
                    } else {
                        format!(
                            "record {}: {} -> {}{} ({})",
                            res.record_id,
                            res.from.as_str(),
                            res.to.as_str(),
                            res.sealed_to
                                .as_deref()
                                .map(|f| format!(" to {f}"))
                                .unwrap_or_default(),
                            res.event_type.as_deref().unwrap_or("class.changed")
                        )
                    };
                    Ok(ControlResponse {
                        v: 1,
                        id: req_id.to_string(),
                        ok: true,
                        message: msg,
                        data: Some(serde_json::to_value(&res)?),
                    })
                }
                Err(e) => Ok(ControlResponse {
                    v: 1,
                    id: req_id.to_string(),
                    ok: false,
                    message: e.to_string(),
                    data: None,
                }),
            }
        }
    }
}

/// Runs the duplicate and closure admission check (`05-work-lifecycle.md` §2.3) and creates the
/// question if admitted. Returns `Ok(Ok(qid))` or `Ok(Err((reason, blocker_id)))`.
pub fn admit_owner_question(
    ledger: &mut Ledger,
    kind: &str,
    statement: &str,
    pool: Option<&str>,
    target: Option<f64>,
    class: &str,
    reopen_closure: Option<&str>,
) -> Result<std::result::Result<String, (String, String)>> {
    admit_question_for_goal(
        ledger,
        kind,
        statement,
        pool,
        target,
        class,
        reopen_closure,
        None,
    )
}

/// [`admit_owner_question`] for a question that belongs to `goal`. A goal that is unknown or closed
/// gives `Err(("goal", message))`; a question of another goal is no duplicate.
#[allow(clippy::too_many_arguments)]
pub fn admit_question_for_goal(
    ledger: &mut Ledger,
    kind: &str,
    statement: &str,
    pool: Option<&str>,
    target: Option<f64>,
    class: &str,
    reopen_closure: Option<&str>,
    goal: Option<&str>,
) -> Result<std::result::Result<String, (String, String)>> {
    if !matches!(kind, "account" | "build" | "lift" | "combine") {
        return Ok(Err(("bad_kind".to_string(), kind.to_string())));
    }
    if !matches!(class, "open" | "private") {
        return Ok(Err(("bad_class".to_string(), class.to_string())));
    }
    if statement.trim().is_empty() {
        return Ok(Err((
            "empty_statement".to_string(),
            "statement required".to_string(),
        )));
    }

    if let Some(goal) = goal {
        let refusal = match ledger.goal_state(goal)?.as_deref() {
            None => format!("goal {goal} does not exist"),
            Some("draft" | "active") => String::new(),
            Some(closed) => format!("goal {goal} is {closed}; it takes no more questions"),
        };
        if !refusal.is_empty() {
            return Ok(Err(("goal".to_string(), refusal)));
        }
    }

    let current_base = ledger.latest_base()?.map(|b| b.0);

    // 1. Duplicate check: non-closed question of same kind and pool on same base.
    if let Some(pool_name) = pool.map(str::trim).filter(|s| !s.is_empty()) {
        let dup: Option<String> = ledger
            .connection()
            .query_row(
                "SELECT id FROM question \
                 WHERE kind = ?1 AND lower(COALESCE(pool, '')) = lower(?2) \
                   AND state <> 'closed' \
                   AND (?3 IS NULL OR base IS NULL OR base = ?3) \
                   AND (?4 IS NULL OR goal IS NULL OR goal = ?4) \
                 LIMIT 1",
                params![kind, pool_name, current_base, goal],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if let Some(dup_id) = dup {
            return Ok(Err(("duplicate".to_string(), dup_id)));
        }
    }

    // 2. Closure check: active (non-reopened, non-withdrawn) closure on current base covering form.
    if reopen_closure.is_none() {
        let stmt_lower = statement.to_ascii_lowercase();
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, form, scope, base FROM claim \
                 WHERE kind = 'closure' AND withdrawn = 0 AND reopened_by IS NULL",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let (cid, form, scope, cbase) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let same_base = match (&current_base, &cbase) {
                (Some(cur), Some(cb)) => cur == cb,
                _ => true,
            };
            if !same_base {
                continue;
            }
            if let Some(ref f) = form {
                let fl = f.trim().to_ascii_lowercase();
                if !fl.is_empty() && stmt_lower.contains(&fl) {
                    return Ok(Err(("closure".to_string(), cid)));
                }
            }
            if let Some(ref sc) = scope {
                let sl = sc.trim().to_ascii_lowercase();
                if !sl.is_empty() && sl.len() >= 6 && stmt_lower.contains(&sl) {
                    return Ok(Err(("closure".to_string(), cid)));
                }
            }
        }
    }

    // Link latest fresh measured price on this pool if one exists for `build`.
    let linked_price: Option<String> = if kind == "build" {
        if let Some(pool_name) = pool.map(str::trim).filter(|s| !s.is_empty()) {
            ledger
                .connection()
                .query_row(
                    "SELECT id FROM claim \
                     WHERE kind = 'price' AND origin = 'measured' AND stale = 0 AND withdrawn = 0 \
                       AND COALESCE(base = \
                             (SELECT id FROM base ORDER BY since DESC, id DESC LIMIT 1), 1) \
                       AND (lower(COALESCE(pool,'')) = lower(?1) OR lower(COALESCE(removed,'')) = lower(?1)) \
                     ORDER BY added_at DESC, id DESC LIMIT 1",
                    [pool_name],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        } else {
            None
        }
    } else {
        None
    };

    let qid = ledger.next_id("q")?;
    let mut ev = json!({
        "id": qid,
        "kind": kind,
        "statement": statement.trim(),
        "class": class,
        "origin": "owner",
        "card_allowance": 3,
        "state": "open",
        "sources": reopen_closure.map(|c| vec![c]).unwrap_or_default(),
    });
    if let Some(p) = pool.map(str::trim).filter(|s| !s.is_empty()) {
        ev["pool"] = json!(p);
    }
    if let Some(t) = target {
        ev["target"] = json!(t);
    }
    if let Some(b) = current_base {
        ev["base"] = json!(b);
    }
    if let Some(pr) = linked_price {
        ev["price"] = json!(pr);
    }
    if let Some(goal) = goal {
        ev["goal"] = json!(goal);
    }

    ledger.append("question.created", "owner", ev)?;
    Ok(Ok(qid))
}

// ---------------------------------------------------------------------------
// Supervisor Configuration & Runtime Structures (M1-01 & M1-06)
// ---------------------------------------------------------------------------

/// Registration of one vendor provider/adapter in a multi-family `Supervisor` (M2-06).
pub struct ProviderRegistration {
    pub provider: ProviderKind,
    pub family: String,
    pub model_name: String,
    pub expected_windows: Vec<String>,
    pub session_ceiling: u32,
    pub adapter: Box<dyn Adapter>,
}

impl ProviderRegistration {
    pub fn new(
        provider: ProviderKind,
        model_name: impl Into<String>,
        expected_windows: Vec<String>,
        session_ceiling: u32,
        adapter: Box<dyn Adapter>,
    ) -> Self {
        Self {
            provider,
            family: provider.family().to_string(),
            model_name: model_name.into(),
            expected_windows,
            session_ceiling,
            adapter,
        }
    }
}

struct RegisteredProvider {
    provider: ProviderKind,
    family: String,
    model_name: String,
    expected_windows: Vec<String>,
    session_ceiling: u32,
    adapter: Box<dyn Adapter>,
    last_idle_probe_at: Option<DateTime<Utc>>,
}

/// Configuration for `Supervisor`.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub home_dir: PathBuf,
    pub work_dir: PathBuf,
    pub pack_dir: PathBuf,
    pub repo_dir: PathBuf,
    pub eval_root: PathBuf,
    pub evaluator_id: String,
    pub eval_binary: Option<PathBuf>,
    pub ask_binary: Option<PathBuf>,
    pub provider_name: String,
    pub family_name: String,
    pub model_name: String,
    pub expected_windows: Vec<String>,
    pub session_ceiling: u32,
    pub fleet_ceiling: u32,
    pub leg_ceiling_secs: i64,
    pub verdict_stop_grace_secs: i64,
    pub hung_timeout_secs: i64,
    pub auto_snapshot_secs: i64,
    pub idle_probe_secs: i64,
    pub evaluator_held_alert_secs: i64,
    pub stop_sigterm_grace_ms: u64,
    pub pacer_config: QuotaPacerConfig,
    pub scheduler_config: SchedulerConfig,
    /// Enable the M2 6-rule scheduler (automatically enabled by `start_multi` when >1 provider).
    pub use_m2_scheduler: bool,
    /// Start a leg only for a goal that is ready for it (`check_goal_start_gate`, 11 §13.4).
    pub require_charter: bool,
    /// Require dated ledger attestations (`training_switch=off`, `clearance=private`) for private work.
    pub enforce_ledger_attestations: bool,
    pub clock_jump_config: ClockJumpConfig,
    pub disk_watermark_config: DiskWatermarkConfig,
    pub heartbeat_config: HeartbeatWatcherConfig,
    pub device_file: Option<PathBuf>,
    pub foreign_pid_file: Option<PathBuf>,
    pub poll_interval_ms: u64,
}

impl SupervisorConfig {
    pub fn new(
        home_dir: impl Into<PathBuf>,
        work_dir: impl Into<PathBuf>,
        pack_dir: impl Into<PathBuf>,
        repo_dir: impl Into<PathBuf>,
        eval_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            home_dir: home_dir.into(),
            work_dir: work_dir.into(),
            pack_dir: pack_dir.into(),
            repo_dir: repo_dir.into(),
            eval_root: eval_root.into(),
            evaluator_id: "eval-1".to_string(),
            eval_binary: None,
            ask_binary: None,
            provider_name: "claude".to_string(),
            family_name: "claude".to_string(),
            model_name: "claude-sonnet".to_string(),
            expected_windows: vec!["week".to_string()],
            session_ceiling: 4,
            fleet_ceiling: 1,
            leg_ceiling_secs: DEFAULT_LEG_CEILING_SECS,
            verdict_stop_grace_secs: DEFAULT_VERDICT_STOP_GRACE_SECS,
            hung_timeout_secs: DEFAULT_HUNG_TIMEOUT_SECS,
            auto_snapshot_secs: DEFAULT_AUTO_SNAPSHOT_SECS,
            idle_probe_secs: DEFAULT_IDLE_PROBE_SECS,
            evaluator_held_alert_secs: DEFAULT_EVALUATOR_HELD_ALERT_SECS,
            stop_sigterm_grace_ms: DEFAULT_STOP_SIGTERM_GRACE_MS,
            pacer_config: QuotaPacerConfig::default(),
            scheduler_config: SchedulerConfig::default(),
            use_m2_scheduler: false,
            require_charter: false,
            enforce_ledger_attestations: false,
            clock_jump_config: ClockJumpConfig::default(),
            disk_watermark_config: DiskWatermarkConfig::default(),
            heartbeat_config: HeartbeatWatcherConfig::default(),
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 25,
        }
    }
}

/// Persisted PID/PGID metadata written to `$HX_HOME/legs/<leg_id>/pid.json` for restart recovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LegPidRecord {
    leg_id: String,
    question_id: String,
    pid: u32,
    pgid: u32,
    clone_dir: PathBuf,
    base_commit: String,
}

/// Runtime state of an in-flight (running or waiting) leg owned by `Supervisor`.
#[derive(Debug, Clone)]
pub struct ActiveLegRuntime {
    pub leg_id: String,
    pub question_id: String,
    pub question_kind: String,
    pub question_class: String,
    pub provider: String,
    pub family: String,
    pub vendor_clearance: Clearance,
    pub sealed_to: Option<String>,
    pub is_d17_lane: bool,
    pub can_request_card: bool,
    pub card_priority: u8,
    pub forbidden_forms: Vec<String>,
    pub target_override: Option<f64>,
    pub base_id: String,
    pub base_commit: String,
    pub clone_dir: PathBuf,
    pub brief_text: String,
    pub brief_hash: String,
    pub handle: SessionHandle,
    pub state: LegStateKind,
    pub started_at: DateTime<Utc>,
    /// Accumulated active agent seconds BEFORE current running slice (excludes parked time!).
    pub accumulated_agent_secs: f64,
    /// Start of current active running slice (`None` while parked).
    pub running_since: Option<DateTime<Utc>>,
    /// Monotonic anchor for current active running slice (immune to wall-clock jumps/host sleep).
    pub running_since_mono: Option<StdDuration>,
    pub last_activity_at: DateTime<Utc>,
    /// Monotonic anchor for last leg activity (immune to wall-clock jumps/host sleep).
    pub last_activity_mono: StdDuration,
    pub last_stream_bytes: u64,
    pub last_auto_snapshot_at: DateTime<Utc>,
    pub quota_before: Vec<QuotaProbeRow>,
    pub continuation_attempted: bool,
    pub parked_waiting: bool,
    pub waiting_for_jobs: Vec<String>,
    pub done_accepted: bool,
    pub last_commit: Option<String>,
    /// Timestamp when a decisive verdict arrived on this leg's question (4-min grace timer, M1-T02a).
    pub verdict_decisive_at: Option<DateTime<Utc>>,
    /// Map of `series_id -> request_id` for updating `inbox/<req_id>.json` when outcomes arrive.
    pub pending_requests: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegStateKind {
    Starting,
    Running,
    Waiting,
}

/// Summary of one `Supervisor::tick()` pass.
#[derive(Debug, Clone, Default)]
pub struct TickReport {
    pub stopped: bool,
    pub stop_all_groups_gone: Option<bool>,
    pub dispatched_legs: Vec<String>,
    pub finalized_legs: Vec<(String, EndClass)>,
    pub refused_reasons: Vec<String>,
    pub processed_controls: usize,
    pub advanced_jobs: usize,
    pub emitted_alerts: Vec<AlertCode>,
    pub leases_suspended: bool,
    pub disk_blocked: bool,
    pub heartbeat_sent: bool,
}

/// Summary of `Supervisor::start()` steps 1..9.
#[derive(Debug, Clone)]
pub struct StartupReport {
    pub run_id: String,
    pub stop_file_present: bool,
    pub reconciled_jobs: usize,
    pub reconciled_legs: Vec<String>,
    pub quota_probed_before_dispatch: bool,
    pub preflight_ok: bool,
}

/// File-drop hook implementation backed by `BenchService` + `EvalAgent`.
struct BenchMeasureQueue<'a> {
    /// Pending measure submissions queued from leg `outbox/` to submit into `BenchService` right after
    /// `FileDropProcessor` finishes borrowing `Ledger`.
    pending_measures: Vec<(String, String, String, String, FileDropRequest)>, // (leg_id, req_id, commit, provisional_job_id, req)
    pending_checks: Vec<(String, String, String)>, // (leg_id, req_id, commit)
    /// Persistent deduplication map `(base_id, commit) -> bench job_id` shared across ticks.
    allocated_jobs: &'a mut BTreeMap<(String, String), String>,
    /// Next expected job sequence number from `BenchService` so provisional inbox IDs match.
    next_job_seq_hint: u64,
}

impl<'a> BenchMeasureQueue<'a> {
    fn new(
        allocated_jobs: &'a mut BTreeMap<(String, String), String>,
        next_job_seq_hint: u64,
    ) -> Self {
        Self {
            pending_measures: Vec::new(),
            pending_checks: Vec::new(),
            allocated_jobs,
            next_job_seq_hint: next_job_seq_hint.max(1),
        }
    }
}

impl FileDropHooks for BenchMeasureQueue<'_> {
    fn on_check(
        &mut self,
        ctx: &LegFileDropContext,
        request_id: &str,
        commit: &str,
        _note: Option<&str>,
        _ledger: &mut Ledger,
    ) -> Result<CheckHookOutcome> {
        self.pending_checks.push((
            ctx.leg_id.clone(),
            request_id.to_string(),
            commit.to_string(),
        ));
        Ok(CheckHookOutcome::Queued { job: None })
    }

    fn on_measure(
        &mut self,
        ctx: &LegFileDropContext,
        request_id: &str,
        commit: &str,
        req: &FileDropRequest,
        _ledger: &mut Ledger,
    ) -> Result<MeasureHookOutcome> {
        if req.kind.as_deref() == Some("exploit") {
            return Ok(MeasureHookOutcome::Refused {
                reason: "not_supported".to_string(),
                detail: "exploit requests are not measured yet; nothing was run".to_string(),
            });
        }
        let key = (ctx.base_id.clone(), commit.to_string());
        if let Some(existing_job) = self.allocated_jobs.get(&key) {
            let mut ans = FileDropAnswer::empty(request_id, "queued", false);
            ans.job = Some(existing_job.clone());
            ans.commit = Some(commit.to_string());
            return Ok(MeasureHookOutcome::ExistingSeries {
                answer: Box::new(ans),
            });
        }
        let job_id = format!("j{}", self.next_job_seq_hint);
        self.next_job_seq_hint += 1;
        self.allocated_jobs.insert(key, job_id.clone());
        self.pending_measures.push((
            ctx.leg_id.clone(),
            request_id.to_string(),
            commit.to_string(),
            job_id.clone(),
            req.clone(),
        ));
        Ok(MeasureHookOutcome::Queued { job: job_id })
    }
}

/// The single long-running supervisor process (D1, M1-01, M1-06, M2-06).
pub struct Supervisor<S: AlertSink> {
    _lock: SupervisorLock,
    config: SupervisorConfig,
    run_id: String,
    pub(crate) bench: BenchService,
    eval_agent: EvalAgent,
    /// The goal with a keeper that takes the place of the scheduler (`12`, section 15).
    pub(crate) keeper: Option<KeeperLoop>,
    zone: WorkerZoneLayout,
    providers: BTreeMap<String, RegisteredProvider>,
    provider_order: Vec<String>,
    scheduler: Scheduler,
    watcher: PublicWatcher,
    stack_manager: StackManager,
    pacer: QuotaPacer,
    pub(crate) clock: Arc<dyn Clock>,
    host_clock: Arc<dyn HostClock>,
    net_probe: Arc<dyn NetworkProbe>,
    disk_probe: Arc<dyn DiskSpaceProbe>,
    pub(crate) host_faults: HostFaultCoordinator,
    disk_manager: DiskWatermarkManager,
    alerts: AlertDispatcher<S>,
    active_legs: BTreeMap<String, ActiveLegRuntime>,
    /// Persistent measure deduplication map `(base_id, commit) -> job_id` across supervisor ticks.
    measure_dedup: BTreeMap<(String, String), String>,
    /// Monotonic timestamp when network entered `Offline` (so offline time never counts as hung/ceiling).
    offline_started_mono: Option<StdDuration>,
    /// Dynamic D27 target fleet size (bounded by `config.fleet_ceiling`).
    target_fleet_legs: usize,
    /// Questions marked for smaller `BriefMode::Compact` brief after a `CONTEXT` failure (M1-T01d).
    compact_brief_questions: BTreeSet<String>,
    /// Questions that already used their one `HUNG` requeue (M1-T01f), hydrated from SQLite on restart.
    hung_requeued_questions: BTreeSet<String>,
    /// Last `start.refused` reason per provider (deduplicates repeated refusals per Spec 07 §8).
    last_refusal: BTreeMap<String, String>,
    /// What the start gate of its goal said last of each question that it refuses.
    goal_refusals: BTreeMap<String, String>,
    /// Timestamp when foreign evaluator process was first continuously seen (M1-T01o).
    foreign_held_since: Option<DateTime<Utc>>,
    /// Last scheduled heartbeat hour we already emitted `heartbeat.sent` for.
    last_heartbeat_slot: Option<DateTime<Utc>>,
    /// Active leg currently occupying the D17 largest-pool lane (if any).
    d17_leg_id: Option<String>,
    /// Conflicting piece pairs needing a Rule 4 `combine` leg.
    conflicting_piece_pairs: Vec<ConflictingPiecePair>,
    /// Cached control flags synchronized from ledger & `STOP` file.
    pub(crate) stopped: bool,
    /// A job may have ended where no loop read it: the next pass looks once.
    has_idle_series: bool,
    pub(crate) disk_above_watermark: bool,
    startup_report: StartupReport,
}

/// The reason of a question that waits for the owner's ruling on a judge issue; the id follows.
const JUDGE_ISSUE_REASON: &str = "judge_issue:";

/// The issue, if it holds a question back: it is posted, not dismissed, its example is in the
/// ledger and reproduces, and no newer version of its judge is locked.
fn open_judge_issue(ledger: &Ledger, issue: &str) -> Result<Option<String>> {
    if !verify_issue_reproducible(ledger, issue)? {
        return Ok(None);
    }
    ledger
        .connection()
        .query_row(
            "SELECT c.id FROM claim c LEFT JOIN judge j ON j.id = c.judge \
             WHERE c.id = ?1 AND COALESCE(j.state, '') <> 'superseded'",
            [issue],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

fn judge_issue_of_blocked_question(ledger: &Ledger, question: &str) -> Result<Option<String>> {
    ledger
        .connection()
        .query_row(
            "SELECT substr(reason, length(?2) + 1) FROM question \
             WHERE id = ?1 AND state = 'blocked' AND substr(reason, 1, length(?2)) = ?2",
            [question, JUDGE_ISSUE_REASON],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

/// Reopens the questions whose judge issue is settled: dismissed, or answered by a new version of
/// the judge.
fn reopen_ruled_questions(ledger: &mut Ledger) -> Result<()> {
    let ruled: Vec<String> = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT q.id FROM question q JOIN claim c ON q.reason = ?1 || c.id \
                 LEFT JOIN judge j ON j.id = c.judge \
                 WHERE q.state = 'blocked' AND (c.withdrawn = 1 OR j.state = 'superseded') \
                 ORDER BY q.id",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([JUDGE_ISSUE_REASON], |r| r.get(0))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        rows.collect::<std::result::Result<_, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
    };
    for id in ruled {
        ledger.append(
            "question.changed",
            "runner",
            json!({"id": id, "state": "open", "reason": "judge_issue_ruled"}),
        )?;
    }
    Ok(())
}

fn parse_provider_kind(name: &str) -> ProviderKind {
    match name {
        "codex" => ProviderKind::Codex,
        "agy" => ProviderKind::Agy,
        _ => ProviderKind::Claude,
    }
}

fn clearance_to_privacy(c: Clearance) -> PrivacyClass {
    match c {
        Clearance::Open => PrivacyClass::Open,
        Clearance::Private => PrivacyClass::Private,
        Clearance::Sealed => PrivacyClass::Sealed,
    }
}

fn privacy_to_clearance(p: PrivacyClass) -> Clearance {
    match p {
        PrivacyClass::Open => Clearance::Open,
        PrivacyClass::Private => Clearance::Private,
        PrivacyClass::Sealed => Clearance::Sealed,
    }
}

/// Runs the supervisor's loop until `stop` is set by a signal (`01-architecture.md` §9). A leg that
/// still runs is recovered by the next start, and no `STOP` file is written.
pub fn run_supervisor<S: AlertSink>(sup: &mut Supervisor<S>, stop: &AtomicBool) -> Result<()> {
    run_until(sup, stop, |_| false)
}

/// [`run_supervisor`] that also ends once `is_over` says so after a pass.
pub(crate) fn run_until<S: AlertSink>(
    sup: &mut Supervisor<S>,
    stop: &AtomicBool,
    is_over: impl Fn(&Supervisor<S>) -> bool,
) -> Result<()> {
    let mut reason = "signal";
    while !stop.load(Ordering::SeqCst) {
        sup.tick()?;
        if is_over(sup) {
            reason = "nothing left to do";
            break;
        }
        for _ in 0..10 {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(StdDuration::from_millis(100));
        }
    }
    sup.bench.ledger_mut().append(
        "supervisor.stopped",
        "supervisor",
        json!({"run": sup.run_id, "reason": reason}),
    )?;
    Ok(())
}

impl<S: AlertSink> Supervisor<S> {
    /// Runs the 9-step startup sequence (`01-architecture.md` §8) for a single provider (M1 mode)
    /// and returns a ready `Supervisor`.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        config: SupervisorConfig,
        adapter: Box<dyn Adapter>,
        clock: Arc<dyn Clock>,
        host_clock: Arc<dyn HostClock>,
        net_probe: Arc<dyn NetworkProbe>,
        disk_probe: Arc<dyn DiskSpaceProbe>,
        alert_sink: S,
    ) -> Result<Self> {
        let reg = ProviderRegistration {
            provider: parse_provider_kind(&config.provider_name),
            family: config.family_name.clone(),
            model_name: config.model_name.clone(),
            expected_windows: config.expected_windows.clone(),
            session_ceiling: config.session_ceiling,
            adapter,
        };
        Self::start_multi(
            config,
            vec![reg],
            clock,
            host_clock,
            net_probe,
            disk_probe,
            alert_sink,
        )
    }

    /// Runs the 9-step startup sequence (`01-architecture.md` §8) for one or more vendor families
    /// (`claude`, `codex`, `agy`), wiring `Scheduler`, `PublicWatcher`, `StackManager`,
    /// `VendorClearance`, and `DispatchGate` (M2-06). Without a registration no leg starts; owner
    /// commands and measures still run.
    #[allow(clippy::too_many_arguments)]
    pub fn start_multi(
        mut config: SupervisorConfig,
        registrations: Vec<ProviderRegistration>,
        clock: Arc<dyn Clock>,
        host_clock: Arc<dyn HostClock>,
        net_probe: Arc<dyn NetworkProbe>,
        disk_probe: Arc<dyn DiskSpaceProbe>,
        alert_sink: S,
    ) -> Result<Self> {
        if registrations.len() > 1 {
            if !config.use_m2_scheduler && config.fleet_ceiling < registrations.len() as u32 {
                config.fleet_ceiling = registrations.len() as u32;
            }
            config.use_m2_scheduler = true;
        }

        // Step 1: Single-instance exclusive lock (exit 3 if already locked).
        let lock = SupervisorLock::acquire(&config.home_dir)?;

        fs::create_dir_all(config.home_dir.join("legs"))?;
        fs::create_dir_all(config.home_dir.join("control").join("outbox"))?;
        fs::create_dir_all(config.home_dir.join("control").join("inbox"))?;
        fs::create_dir_all(config.work_dir.join("legs"))?;

        // Step 2 & Step 4: Open ledger (cuts torn last line, verifies/rebuilds view) & load/validate pack.
        let mut bench = BenchService::open(&config.home_dir, &config.pack_dir, &config.repo_dir)?;

        let mut eval_agent = EvalAgent::new(&config.eval_root, &config.evaluator_id)?;
        if let Some(ref bin) = config.eval_binary {
            eval_agent = eval_agent.with_eval_binary(bin.clone());
        }

        let zone = WorkerZoneLayout::new(&config.work_dir, &config.repo_dir);
        let watcher = PublicWatcher::open(&config.home_dir)?;
        let stack_manager = StackManager::new(&config.repo_dir);
        config.scheduler_config.require_charter = config.require_charter;
        let scheduler = Scheduler::new(config.scheduler_config.clone());
        let mut alerts =
            AlertDispatcher::with_state_file(alert_sink, config.home_dir.join("alerts_state.json"));
        let now = clock.now();
        let now_mono = host_clock.monotonic_now();
        let run_id = format!("r{}", now.timestamp());

        let provider_names: Vec<String> = registrations
            .iter()
            .map(|r| r.provider.as_str().to_string())
            .collect();

        // Step 3: Append `supervisor.started` and read STOP/pause/lease state.
        bench.ledger_mut().append(
            "supervisor.started",
            "supervisor",
            json!({
                "run": run_id,
                "pid": std::process::id(),
                "settings": {
                    "provider": (!provider_names.is_empty()).then_some(&config.provider_name),
                    "providers": provider_names,
                    "fleet_ceiling": config.fleet_ceiling,
                    "reserve_q": config.pacer_config.reserve_q,
                    "burst_b": config.pacer_config.burst_b,
                    "use_m2_scheduler": config.use_m2_scheduler,
                },
            }),
        )?;

        let stop_file_present = config.home_dir.join("STOP").exists();

        // Step 5: Reconcile unfinished jobs BY ID on the evaluator (M0-T07, M1-T01m, M1-T01p).
        let reconciled_jobs = match bench.reconcile(&eval_agent) {
            Ok(rep) => rep.actions.len(),
            Err(_) => 0,
        };

        // Step 6: Reconcile running/starting legs from previous supervisor run (kill pgids,
        // snapshot clones, requeue open/active questions once; leave `waiting` legs untouched!).
        let editable_patterns = bench.pack().editable.clone();
        let reconciled_legs = reconcile_previous_legs(
            &config.home_dir,
            &zone.legs_dir(),
            &config.repo_dir,
            &editable_patterns,
            bench.ledger_mut(),
        )?;

        // Hydrate `waiting` (parked) legs from SQLite so they are not orphaned across restarts!
        let hydrated_waiting_legs =
            hydrate_waiting_legs_from_ledger(&zone.legs_dir(), bench.ledger(), now, now_mono)?;
        let hung_requeued_questions = hydrate_hung_requeued_questions(bench.ledger())?;

        // Hydrate persistent measure deduplication map from non-refused jobs in bench state.
        let mut measure_dedup: BTreeMap<(String, String), String> = BTreeMap::new();
        for job in bench.state().jobs.values() {
            if job.state != JobState::Refused && job.state != JobState::Void {
                if let Some(base_id) = bench.state().base_ids.get(&job.base_commit) {
                    measure_dedup
                        .entry((base_id.clone(), job.commit_hash.clone()))
                        .or_insert_with(|| job.id.clone());
                }
            }
        }

        // Initialize QuotaPacer & register every provider.
        let mut pacer = QuotaPacer::new(config.pacer_config.clone());
        let mut providers = BTreeMap::new();
        let mut provider_order = Vec::with_capacity(registrations.len());
        let mut all_preflight_ok = true;
        let mut quota_probed_before_dispatch = false;

        for reg in registrations {
            let pname = reg.provider.as_str().to_string();
            pacer.register_provider(&pname, reg.expected_windows.clone(), reg.session_ceiling);
            restore_provider_state_from_ledger(&pname, bench.ledger(), &mut pacer)?;

            // Step 7: Run adapter preflight (no model calls).
            let preflight = reg.adapter.preflight();
            if !preflight.ok {
                all_preflight_ok = false;
                if let Some(reason) = preflight.reason {
                    handle_preflight_failure(
                        &pname,
                        reason,
                        now,
                        &mut pacer,
                        bench.ledger_mut(),
                        &mut alerts,
                    )?;
                }
            }

            // Step 8: Probe quota for every open provider BEFORE any dispatch (M1-T01m!).
            let mut probed_this = false;
            if preflight.ok && !stop_file_present {
                if let Ok(rows) = reg.adapter.probe_quota() {
                    if !rows.is_empty() {
                        probed_this = true;
                        quota_probed_before_dispatch = true;
                        for row in &rows {
                            let (sample, _) = pacer.record_sample(row, None, false);
                            if sample.used.is_some() {
                                bench.ledger_mut().append(
                                    "quota.sampled",
                                    "runner",
                                    sample.to_event_data(),
                                )?;
                            }
                        }
                    }
                }
            }

            provider_order.push(pname.clone());
            providers.insert(
                pname,
                RegisteredProvider {
                    provider: reg.provider,
                    family: reg.family,
                    model_name: reg.model_name,
                    expected_windows: reg.expected_windows,
                    session_ceiling: reg.session_ceiling,
                    adapter: reg.adapter,
                    last_idle_probe_at: if probed_this { Some(now) } else { None },
                },
            );
        }

        let host_faults = HostFaultCoordinator::new(config.clock_jump_config, host_clock.as_ref());
        let disk_manager = DiskWatermarkManager::new(config.disk_watermark_config);

        let startup_report = StartupReport {
            run_id: run_id.clone(),
            stop_file_present,
            reconciled_jobs,
            reconciled_legs,
            quota_probed_before_dispatch,
            preflight_ok: all_preflight_ok,
        };

        let target_fleet_legs = (config.fleet_ceiling as usize).max(1);
        let mut sup = Self {
            _lock: lock,
            config,
            run_id,
            bench,
            eval_agent,
            keeper: None,
            zone,
            providers,
            provider_order,
            scheduler,
            watcher,
            stack_manager,
            pacer,
            clock,
            host_clock,
            net_probe,
            disk_probe,
            host_faults,
            disk_manager,
            alerts,
            active_legs: hydrated_waiting_legs,
            measure_dedup,
            offline_started_mono: None,
            target_fleet_legs,
            compact_brief_questions: BTreeSet::new(),
            hung_requeued_questions,
            last_refusal: BTreeMap::new(),
            goal_refusals: BTreeMap::new(),
            foreign_held_since: None,
            last_heartbeat_slot: None,
            d17_leg_id: None,
            conflicting_piece_pairs: Vec::new(),
            stopped: stop_file_present,
            has_idle_series: true,
            disk_above_watermark: false,
            startup_report,
        };

        // Step 9: Process any waiting owner control requests (unless STOP file forces idle).
        sup.give_up_taken_requests()?;
        if !stop_file_present {
            let _ = sup.process_control_outbox(now);
        }

        Ok(sup)
    }

    pub fn startup_report(&self) -> &StartupReport {
        &self.startup_report
    }

    pub fn config(&self) -> &SupervisorConfig {
        &self.config
    }

    pub fn bench(&self) -> &BenchService {
        &self.bench
    }

    pub fn bench_mut(&mut self) -> &mut BenchService {
        &mut self.bench
    }

    pub fn ledger(&self) -> &Ledger {
        self.bench.ledger()
    }

    pub fn ledger_mut(&mut self) -> &mut Ledger {
        self.bench.ledger_mut()
    }

    pub fn eval_agent(&self) -> &EvalAgent {
        &self.eval_agent
    }

    pub fn pacer(&self) -> &QuotaPacer {
        &self.pacer
    }

    pub fn pacer_mut(&mut self) -> &mut QuotaPacer {
        &mut self.pacer
    }

    pub fn alerts(&self) -> &AlertDispatcher<S> {
        &self.alerts
    }

    pub fn alerts_mut(&mut self) -> &mut AlertDispatcher<S> {
        &mut self.alerts
    }

    pub fn active_legs(&self) -> &BTreeMap<String, ActiveLegRuntime> {
        &self.active_legs
    }

    pub fn active_legs_mut(&mut self) -> &mut BTreeMap<String, ActiveLegRuntime> {
        &mut self.active_legs
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    pub fn watcher(&self) -> &PublicWatcher {
        &self.watcher
    }

    pub fn watcher_mut(&mut self) -> &mut PublicWatcher {
        &mut self.watcher
    }

    pub fn stack_manager(&self) -> &StackManager {
        &self.stack_manager
    }

    pub fn provider_names(&self) -> &[String] {
        &self.provider_order
    }

    pub fn set_conflicting_piece_pairs(&mut self, pairs: Vec<ConflictingPiecePair>) {
        self.conflicting_piece_pairs = pairs;
    }

    /// Replaces the primary provider's adapter (M1 compatibility).
    pub fn replace_adapter(&mut self, adapter: Box<dyn Adapter>) {
        let primary = self.config.provider_name.clone();
        if let Some(reg) = self.providers.get_mut(&primary) {
            reg.adapter = adapter;
        }
    }

    /// Replaces a named provider's adapter (`claude`, `codex`, `agy`).
    pub fn replace_provider_adapter(
        &mut self,
        provider: &str,
        adapter: Box<dyn Adapter>,
    ) -> Result<()> {
        let reg = self.providers.get_mut(provider).ok_or_else(|| {
            BenchError::InvalidJob(format!("unknown registered provider '{provider}'"))
        })?;
        reg.adapter = adapter;
        Ok(())
    }

    /// Polls the public-list watcher at the supervisor's current clock time (M2-08 / M2-T05),
    /// routing `AlertCode::BarMoved` through the supervisor's alert dispatcher.
    pub fn poll_public_watcher(&mut self, client: &mut dyn OfficialClient) -> Result<PollOutcome> {
        let now = self.clock.now();
        self.watcher
            .poll_with_alerts(client, self.bench.ledger_mut(), now, Some(&mut self.alerts))
    }

    /// Absorbs a better public tree automatically (D18 / M2-12 / M2-T06b): ports stack patch by
    /// patch, checks exactness, measures whole stack, marks all prices stale, runs standing
    /// counters, and queues the Rule 2 new-base `account` question before any build leg.
    pub fn absorb_public_base_change(
        &mut self,
        spec: NewPublicBaseSpec,
    ) -> Result<BaseChangeReport> {
        self.stack_manager
            .absorb_base_change(&mut self.bench, &self.eval_agent, spec)
    }

    /// Ports an `open` lift patch onto our private champion stack and measures it at priority 3
    /// (M2-09 / M2-T05).
    pub fn port_lift_patch(&mut self, req: LiftPortRequest) -> Result<LiftPortOutcome> {
        self.stack_manager
            .port_lift_patch(&mut self.bench, &self.eval_agent, req)
    }

    /// Checks active closures against a newly recorded fact claim and files reopen `build`
    /// questions for touched closures only (M2-11 / M2-T06a).
    pub fn register_fact_and_check_reopens(&mut self, fact_claim_id: &str) -> Result<Vec<String>> {
        check_and_file_reopens(self.bench.ledger_mut(), fact_claim_id).map_err(BenchError::Core)
    }

    /// Abruptly kills an active leg's process group without marking `stopped_by_harness` so the
    /// next `tick()` detects the unplanned crash, snapshots the clone, marks the leg `lost`
    /// (`ERROR`), and triggers cross-family takeover (M2-06 / M2-T02).
    pub fn kill_active_leg(&mut self, leg_id: &str) -> Result<bool> {
        let Some(leg) = self.active_legs.get(leg_id) else {
            return Ok(false);
        };
        let pgid = leg.handle.pgid;
        let gone = stop_process_group(pgid, StdDuration::from_millis(50));
        Ok(gone)
    }

    /// Computes effective vendor clearance for `provider` by intersecting adapter preflight
    /// clearance with dated ledger attestations (`compute_vendor_clearance`, D36).
    pub fn effective_vendor_clearance(
        &self,
        provider: &str,
        preflight_clearance: Option<Clearance>,
    ) -> Clearance {
        let has_ledger_attest = self
            .bench
            .ledger()
            .get_state(&format!("attest:{provider}:clearance"))
            .ok()
            .flatten()
            .is_some()
            || self
                .bench
                .ledger()
                .get_state(&format!("attest:{provider}:training_switch"))
                .ok()
                .flatten()
                .is_some();

        let ledger_cl = if self.config.enforce_ledger_attestations || has_ledger_attest {
            compute_vendor_clearance(self.bench.ledger(), provider)
                .map(|vc| privacy_to_clearance(vc.clearance))
                .unwrap_or(Clearance::Open)
        } else if provider == "agy" {
            // D36: Google defaults to Open unless explicitly attested.
            Clearance::Open
        } else {
            preflight_clearance.unwrap_or(Clearance::Private)
        };

        let pf_cl = preflight_clearance.unwrap_or(if provider == "agy" {
            Clearance::Open
        } else {
            Clearance::Private
        });

        ledger_cl.min(pf_cl)
    }

    /// Polls active (non-waiting) leg children using `Adapter::try_wait` until all have exited
    /// or `timeout_ms` elapses (reaping exited processes cleanly so no zombies linger).
    pub fn wait_for_active_legs_exit(&mut self, timeout_ms: u64) -> Result<bool> {
        let deadline = Instant::now() + StdDuration::from_millis(timeout_ms);
        loop {
            let mut any_running = false;
            for leg in self.active_legs.values_mut() {
                if leg.state == LegStateKind::Waiting {
                    continue;
                }
                if leg.handle.exit_code.is_some() || leg.handle.signal.is_some() {
                    continue;
                }
                if let Some(reg) = self.providers.get(&leg.provider) {
                    match reg.adapter.try_wait(&mut leg.handle) {
                        Ok(true) => {}
                        Ok(false) => {
                            any_running = true;
                        }
                        Err(hx_adapters::AdapterError::Io(ref e))
                            if e.raw_os_error() == Some(10) =>
                        {
                            // ECHILD: child was already reaped externally or by kill_active_leg.
                            if leg.handle.exit_code.is_none() && leg.handle.signal.is_none() {
                                leg.handle.signal = Some(9);
                                leg.handle.exit_code = Some(137);
                            }
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            if !any_running {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(StdDuration::from_millis(10));
        }
    }

    /// Explicitly marks a leg as parked (`waiting`), reaping its process cleanly before freeing
    /// its provider slot and stopping its agent-time ceiling clock (M1-06, M1-T01f, M1-T01o).
    pub fn park_leg(&mut self, leg_id: &str, waiting_for: Vec<String>) -> Result<()> {
        let now_mono = self.host_clock.monotonic_now();
        let editable = self.bench.pack().editable.clone();
        let repo = self.config.repo_dir.clone();

        // Reap (or politely stop and reap) the leg process BEFORE marking it `Waiting` so no
        // zombie child process leaks while parked.
        let (question_id, clone_dir, base_commit) = {
            let leg = self
                .active_legs
                .get_mut(leg_id)
                .ok_or_else(|| BenchError::InvalidJob(format!("unknown active leg '{leg_id}'")))?;
            if leg.state != LegStateKind::Waiting
                && leg.handle.exit_code.is_none()
                && leg.handle.signal.is_none()
            {
                if let Some(reg) = self.providers.get(&leg.provider) {
                    let deadline = Instant::now() + StdDuration::from_millis(200);
                    let mut reaped = false;
                    loop {
                        match reg.adapter.try_wait(&mut leg.handle) {
                            Ok(true) => {
                                reaped = true;
                                break;
                            }
                            Ok(false) => {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                std::thread::sleep(StdDuration::from_millis(10));
                            }
                            Err(hx_adapters::AdapterError::Io(ref e))
                                if e.raw_os_error() == Some(10) =>
                            {
                                leg.handle.signal = Some(9);
                                leg.handle.exit_code = Some(137);
                                reaped = true;
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    if !reaped {
                        let _ = reg.adapter.stop(&mut leg.handle, StopReason::OwnerStop);
                        let _ = reg.adapter.try_wait(&mut leg.handle);
                    }
                }
            }
            if let Some(since_mono) = leg.running_since_mono.take() {
                leg.accumulated_agent_secs += now_mono.saturating_sub(since_mono).as_secs_f64();
            }
            leg.running_since = None;
            leg.state = LegStateKind::Waiting;
            leg.parked_waiting = true;
            leg.waiting_for_jobs = waiting_for.clone();
            (
                leg.question_id.clone(),
                leg.clone_dir.clone(),
                leg.base_commit.clone(),
            )
        };

        if clone_dir.exists() {
            let _ = snapshot_and_commit(
                &repo,
                &clone_dir,
                leg_id,
                &base_commit,
                &editable,
                SnapshotCause::Auto,
                Some(self.bench.ledger_mut()),
                None,
            );
        }

        self.bench.ledger_mut().append(
            "leg.changed",
            "runner",
            json!({
                "id": leg_id,
                "state": "waiting",
                "waiting_for": waiting_for,
            }),
        )?;

        let any_other_running = self.active_legs.values().any(|l| {
            l.question_id == question_id && l.leg_id != leg_id && l.state != LegStateKind::Waiting
        });
        if !any_other_running {
            self.bench.ledger_mut().append(
                "question.changed",
                "runner",
                json!({
                    "id": question_id,
                    "state": "waiting",
                }),
            )?;
        }
        Ok(())
    }

    /// Notifies the supervisor that a verdict was published on `question_id` (`05-work-lifecycle.md`
    /// §2.5, M1-T02a, M1-T01o).
    ///
    /// Decisive outcomes depend on question kind (`05 §2.5`):
    /// - `build`: closed by `accepted` or `rider`; left open by `level`/`worse`/`stopped`/`unresolved`.
    /// - `lift` / `combine`: closed by the first terminal verdict (`accepted`, `rider`, `level`,
    ///   `worse`, `stopped`, `unresolved`).
    ///
    /// When decisive, closes the question DIRECTLY so a clean `./ask done` during the 4-minute
    /// grace window never reopens an accepted/closed question; starts the 4-min grace timer on
    /// running legs and closes parked (`waiting`) legs immediately.
    pub fn notify_verdict_on_question(
        &mut self,
        question_id: &str,
        verdict_id: &str,
        outcome: &str,
    ) -> Result<()> {
        let now = self.clock.now();
        let q_row: Option<(String, String)> = self
            .bench
            .ledger()
            .connection()
            .query_row(
                "SELECT kind, state FROM question WHERE id = ?1",
                [question_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let q_kind = q_row.as_ref().map(|(k, _)| k.as_str()).unwrap_or("build");
        let q_already_closed = q_row.as_ref().is_some_and(|(_, s)| s == "closed");

        let is_decisive = match q_kind {
            "lift" | "combine" => matches!(
                outcome,
                "accepted" | "rider" | "level" | "worse" | "stopped" | "unresolved"
            ),
            _ => matches!(outcome, "accepted" | "rider"),
        };
        let close_answer = match outcome {
            "stopped" | "unresolved" => "partial",
            other => other,
        };

        // Close the question directly when the verdict is decisive per `05 §2.5` (regardless of
        // whether legs are running, waiting, or already ended).
        if is_decisive && !q_already_closed {
            self.bench.ledger_mut().append(
                "question.changed",
                "runner",
                json!({
                    "id": question_id,
                    "state": "closed",
                    "answer": close_answer,
                    "reason": verdict_id,
                }),
            )?;
            let _ = lift_embargo_on_question_closed(self.bench.ledger_mut(), question_id);
        }

        let leg_ids: Vec<String> = self
            .active_legs
            .values()
            .filter(|l| l.question_id == question_id)
            .map(|l| l.leg_id.clone())
            .collect();

        for lid in leg_ids {
            let is_waiting = self
                .active_legs
                .get(&lid)
                .is_some_and(|l| l.state == LegStateKind::Waiting);
            if is_waiting {
                let leg = self.active_legs.remove(&lid).unwrap();
                let mut end_ev = json!({
                    "id": leg.leg_id,
                    "state": "closed",
                    "end_class": "OK",
                    "agent_seconds": leg.accumulated_agent_secs,
                });
                if let Some(ref c) = leg.last_commit {
                    end_ev["commit"] = json!(c);
                }
                self.bench
                    .ledger_mut()
                    .append("leg.ended", "runner", end_ev)?;
                self.remove_pid_record(&leg.leg_id);
                if !is_decisive && !q_already_closed {
                    let any_other = self
                        .active_legs
                        .values()
                        .any(|l| l.question_id == question_id);
                    if !any_other {
                        self.bench.ledger_mut().append(
                            "question.changed",
                            "runner",
                            json!({
                                "id": question_id,
                                "state": "open",
                            }),
                        )?;
                    }
                }
            } else if is_decisive {
                if let Some(leg) = self.active_legs.get_mut(&lid) {
                    if leg.verdict_decisive_at.is_none() {
                        leg.verdict_decisive_at = Some(now);
                    }
                }
            }
        }
        Ok(())
    }

    /// Executes the full `hx stop` / `STOP`-file shutdown sequence within 30 seconds
    /// (`01-architecture.md` §9, M1-T02b). Idempotent: calling again when already stopped
    /// verifies the ledger and returns without duplicating `control.changed` / `supervisor.stopped`.
    ///
    /// Returns `true` if every leg's process group is confirmed gone and ledger verification passed.
    pub fn execute_stop(&mut self) -> Result<bool> {
        write_stop_file(&self.config.home_dir)?;
        let sessions_gone = self.stop_sessions();

        if self.stopped && self.active_legs.is_empty() {
            let consistent = self.bench.ledger().verify()?;
            return Ok(sessions_gone && consistent);
        }

        // 1. Append control event; from here nothing is dispatched.
        self.bench.ledger_mut().append(
            "control.changed",
            "owner",
            json!({
                "control": "stop",
                "active": true,
            }),
        )?;
        self.stopped = true;

        // 2 & 3. End every running leg's process group (SIGTERM -> SIGKILL), snapshot clone, close leg.
        let now_mono = self.host_clock.monotonic_now();
        let grace = StdDuration::from_millis(self.config.stop_sigterm_grace_ms);
        let editable = self.bench.pack().editable.clone();
        let repo = self.config.repo_dir.clone();

        let leg_ids: Vec<String> = self.active_legs.keys().cloned().collect();
        let mut all_groups_gone = sessions_gone;

        for lid in leg_ids {
            let Some(mut leg) = self.active_legs.remove(&lid) else {
                continue;
            };
            if leg.state != LegStateKind::Waiting {
                if let Some(reg) = self.providers.get(&leg.provider) {
                    let _ = reg.adapter.stop(&mut leg.handle, StopReason::OwnerStop);
                }
                if is_process_group_alive(leg.handle.pgid) {
                    let gone = stop_process_group(leg.handle.pgid, grace);
                    if !gone {
                        all_groups_gone = false;
                    }
                }
            }
            if self.d17_leg_id.as_deref() == Some(leg.leg_id.as_str()) {
                self.d17_leg_id = None;
            }

            let mut commit_opt = leg.last_commit.clone();
            if leg.clone_dir.exists() {
                if let Ok(SnapshotOutcome::Committed { commit, .. }) = snapshot_and_commit(
                    &repo,
                    &leg.clone_dir,
                    &leg.leg_id,
                    &leg.base_commit,
                    &editable,
                    SnapshotCause::End,
                    Some(self.bench.ledger_mut()),
                    None,
                ) {
                    commit_opt = Some(commit);
                }
            }

            let agent_secs = leg_elapsed_agent_secs_mono(&leg, now_mono);
            let mut end_ev = json!({
                "id": leg.leg_id,
                "state": "closed",
                "end_class": "OK",
                "agent_seconds": agent_secs,
            });
            if let Some(c) = commit_opt {
                end_ev["commit"] = json!(c);
            }
            self.bench
                .ledger_mut()
                .append("leg.ended", "runner", end_ev)?;
            self.remove_pid_record(&leg.leg_id);

            // Return active question to `open` (if not already closed/blocked).
            let q_state: Option<String> = self
                .bench
                .ledger()
                .connection()
                .query_row(
                    "SELECT state FROM question WHERE id = ?1",
                    [&leg.question_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if matches!(q_state.as_deref(), Some("active" | "waiting")) {
                self.bench.ledger_mut().append(
                    "question.changed",
                    "runner",
                    json!({
                        "id": leg.question_id,
                        "state": "open",
                    }),
                )?;
            }
        }

        // 4. Cancel running evaluator jobs (non-blocking if evaluator unreachable).
        let _ = self.bench.cancel_running_jobs_for_stop(&self.eval_agent);

        // 5. Flush & verify ledger consistency.
        let consistent = self.bench.ledger().verify()?;

        // 6. Append `supervisor.stopped`.
        self.bench.ledger_mut().append(
            "supervisor.stopped",
            "supervisor",
            json!({
                "run": self.run_id,
                "reason": "owner_stop",
                "consistent": consistent,
            }),
        )?;

        Ok(all_groups_gone && consistent)
    }

    /// Executes one full pass of the supervisor loop (`01-architecture.md` §4.1):
    /// reconcile -> probe -> collect -> schedule -> dispatch.
    pub fn tick(&mut self) -> Result<TickReport> {
        let report = self.pass()?;
        self.tick_services(self.clock.now(), self.host_clock.monotonic_now())?;
        Ok(report)
    }

    fn pass(&mut self) -> Result<TickReport> {
        let mut report = TickReport::default();
        let now = self.clock.now();
        let now_mono = self.host_clock.monotonic_now();

        // 0. Check STOP file on disk. Always answer any pending `control/outbox/` commands
        //    (such as `hx stop`, which writes `STOP` before writing `control/outbox/<id>.json`!)
        //    so `hx stop` never times out waiting for `control/inbox/<id>.json`.
        let stop_file_present = self.config.home_dir.join("STOP").exists();
        if stop_file_present && !self.stopped {
            let clean = self.execute_stop()?;
            report.processed_controls = self.process_control_outbox(now)?;
            report.stopped = self.stopped;
            report.stop_all_groups_gone = Some(clean);
            if self.stopped {
                return Ok(report);
            }
        } else if !stop_file_present && self.stopped {
            // Owner removed STOP file / ran `hx resume`.
            self.stopped = false;
            self.has_idle_series = true;
        }

        // 1. Process owner control outbox (`$HX_HOME/control/outbox/`) early so stop/pause/resume/lease take effect now.
        report.processed_controls += self.process_control_outbox(now)?;
        if self.stopped {
            report.stopped = true;
            return Ok(report);
        }

        // 2. Probe host faults (clock jump & network cut, M1-T01n).
        let fault_poll = self.host_faults.poll(
            self.host_clock.as_ref(),
            self.net_probe.as_ref(),
            Some(self.bench.ledger_mut()),
            Some(&mut self.alerts),
        )?;
        report.leases_suspended = fault_poll.leases_suspended;

        // Shift running legs' wall-clock anchors by any detected wall-clock jump (host sleep / NTP),
        // and track monotonic offline intervals so offline/sleep time NEVER kills running legs as
        // `HUNG` or `Ceiling` (`01 §4.1`, `07 §6`, `09 §4`, M1-T01n).
        if let Some(ref jump) = fault_poll.clock_jump {
            let delta = Duration::seconds(jump.jump_seconds);
            for leg in self.active_legs.values_mut() {
                if leg.state != LegStateKind::Waiting {
                    leg.last_activity_at += delta;
                    if let Some(ref mut rs) = leg.running_since {
                        *rs += delta;
                    }
                    leg.last_activity_mono = now_mono;
                }
            }
        }
        match fault_poll.network.state {
            NetworkState::Offline { .. } => {
                self.offline_started_mono.get_or_insert(now_mono);
            }
            NetworkState::Reconciling { .. } | NetworkState::Online => {
                if let Some(off_start) = self.offline_started_mono.take() {
                    let off_delta = now_mono.saturating_sub(off_start);
                    let off_chrono =
                        Duration::from_std(off_delta).unwrap_or_else(|_| Duration::seconds(0));
                    for leg in self.active_legs.values_mut() {
                        if leg.state != LegStateKind::Waiting {
                            leg.last_activity_mono += off_delta;
                            if let Some(ref mut rsm) = leg.running_since_mono {
                                *rsm += off_delta;
                            }
                            leg.last_activity_at += off_chrono;
                            if let Some(ref mut rs) = leg.running_since {
                                *rs += off_chrono;
                            }
                        }
                    }
                }
            }
        }

        // Remember whether this tick must suppress hung/ceiling checks even if reconciliation below
        // lifts lease suspension within the same tick!
        let suppress_hung_this_tick =
            fault_poll.suppress_hung_checks || fault_poll.clock_jump.is_some();

        if fault_poll.reconcile_required && self.net_probe.is_online() {
            // Probe quota for all providers (skipping concurrent codex/agy probes) before lifting suspension!
            let quota_ok = self.probe_all_providers_quota_idle(now)?;
            let _ = self.host_faults.reconcile_after_fault(
                &mut self.bench,
                &self.eval_agent,
                quota_ok,
                Some(&mut self.alerts),
            )?;
            self.has_idle_series = true;
            report.leases_suspended = self.host_faults.leases_suspended();
        }

        // 3. Probe disk watermark & clean up closed clones / old raw streams (M1-T01t).
        let disk_rep = self.disk_manager.check_and_cleanup(
            &self.config.home_dir,
            &self.zone.legs_dir(),
            self.bench.ledger_mut(),
            self.disk_probe.as_ref(),
            &mut self.alerts,
            now,
        )?;
        self.disk_above_watermark = !disk_rep.allow_new_legs;
        report.disk_blocked = self.disk_above_watermark;
        if disk_rep.alert_emitted {
            report.emitted_alerts.push(AlertCode::DiskLow);
        }

        // 4. Wake Closed/Paced providers whose `until <= now` by probing quota first (Spec 07 §6),
        //    and recover session_limit after 24h clean windows.
        self.maybe_wake_providers(now, &mut report)?;

        // 5. Lease ending alert (60 min before expiry while open questions exist, Spec 09 §4).
        self.check_lease_ending_alert(now, &mut report)?;

        // 6. Heartbeat check (emit `heartbeat.sent` at fixed UTC hour, Spec 09 §6.2).
        if self.maybe_emit_heartbeat(now)? {
            report.heartbeat_sent = true;
        }

        // 7. Advance evaluator jobs & check foreign device holder / D21 null freeze.
        //    Runs even when all providers are waiting on quota (M1-T01a)!
        report.advanced_jobs = self.advance_evaluator_jobs(now, &mut report)?;

        // 8. Collect active leg outboxes (`./ask` verbs) and monitor running leg processes.
        self.collect_active_legs(now, now_mono, suppress_hung_this_tick, &mut report)?;

        // A question that waited for a ruling on the judge goes on once the owner has ruled.
        reopen_ruled_questions(self.bench.ledger_mut())?;

        // 9. Schedule & Dispatch next open question (checks 1..9 in exact order!). A goal with a
        //    keeper has tasks and no questions.
        if self.keeper.is_some() {
            self.tick_keeper(now, now_mono)?;
        } else if !self.stopped {
            self.schedule_and_dispatch(now, &mut report)?;
        }

        Ok(report)
    }

    /// The files of `$HX_HOME/control/outbox/` with this extension, in order, each with its id.
    fn control_files(&self, extension: &str) -> Result<Vec<(String, PathBuf)>> {
        let outbox = self.config.home_dir.join("control").join("outbox");
        let mut files = Vec::new();
        for entry in fs::read_dir(&outbox)? {
            let path = entry?.path();
            let id = path.file_stem().and_then(|s| s.to_str());
            if let Some(id) = id.filter(|id| !id.starts_with('.')) {
                if path.extension().is_some_and(|e| e == extension) && path.is_file() {
                    files.push((id.to_string(), path));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    fn answer_control(&self, id: &str, taken: &Path, answer: &ControlResponse) -> Result<()> {
        let inbox = self.config.home_dir.join("control").join("inbox");
        atomic_write_bytes(
            &inbox.join(format!("{id}.json")),
            &serde_json::to_vec(answer)?,
        )?;
        let _ = fs::remove_file(taken);
        Ok(())
    }

    /// A request that an earlier supervisor took up and did not answer is never applied again.
    fn give_up_taken_requests(&self) -> Result<()> {
        for (id, taken) in self.control_files("taken")? {
            let answer = ControlResponse::refused(
                &id,
                "the supervisor ended while it held this request: its result is not known, \
                 look at the ledger before asking again",
            );
            self.answer_control(&id, &taken, &answer)?;
        }
        Ok(())
    }

    /// Processes all pending requests in `$HX_HOME/control/outbox/`.
    fn process_control_outbox(&mut self, now: DateTime<Utc>) -> Result<usize> {
        let mut count = 0usize;
        for (id, path) in self.control_files("json")? {
            // One rename decides between this supervisor and an owner who withdraws.
            let taken = path.with_extension("taken");
            if fs::rename(&path, &taken).is_err() {
                continue;
            }
            let request = fs::read(&taken)
                .ok()
                .and_then(|raw| serde_json::from_slice::<ControlRequest>(&raw).ok());
            let answer = match request {
                None => ControlResponse::refused(
                    &id,
                    "the request could not be read: nothing was recorded",
                ),
                Some(req) if req.expires_at.is_some_and(|end| Utc::now() > end) => {
                    ControlResponse::refused(&id, "asked too long ago: nothing was recorded")
                }
                Some(req) => self.apply_control(&req, now)?,
            };
            self.answer_control(&id, &taken, &answer)?;
            count += 1;
        }
        Ok(count)
    }

    fn apply_control(
        &mut self,
        req: &ControlRequest,
        now: DateTime<Utc>,
    ) -> Result<ControlResponse> {
        if matches!(req.command, OwnerCommand::Stop) {
            let clean = self.execute_stop()?;
            return Ok(ControlResponse {
                v: 1,
                id: req.id.clone(),
                ok: clean,
                message: if clean {
                    "stopped cleanly; all process groups gone and ledger verified".to_string()
                } else {
                    "stop completed with warnings (check process groups / ledger)".to_string()
                },
                data: Some(json!({"all_groups_gone": clean})),
            });
        }
        if matches!(req.command, OwnerCommand::Interrupt) {
            self.interrupt_keeper(now)?;
        }
        let answer = apply_owner_command(
            &self.config.home_dir,
            self.bench.ledger_mut(),
            &req.id,
            &req.command,
            now,
        )?;
        if matches!(req.command, OwnerCommand::Resume { provider: None }) {
            self.stopped = false;
            self.has_idle_series = true;
        }
        Ok(answer)
    }

    /// Returns true if probing `provider` right now would violate D4 / isolation because
    /// a leg is currently running on `codex` or `agy`.
    fn provider_busy_for_probe(&self, provider: &str) -> bool {
        matches!(provider, "codex" | "agy")
            && self
                .active_legs
                .values()
                .any(|l| l.provider == provider && l.state != LegStateKind::Waiting)
    }

    fn probe_provider_quota_idle(&mut self, provider: &str, now: DateTime<Utc>) -> Result<bool> {
        if self.provider_busy_for_probe(provider) {
            return Ok(false);
        }
        let rows_res = self
            .providers
            .get(provider)
            .map(|reg| reg.adapter.probe_quota());
        match rows_res {
            Some(Ok(rows)) if !rows.is_empty() => {
                for row in &rows {
                    let (sample, _) = self.pacer.record_sample(row, None, true);
                    if sample.used.is_some() {
                        self.bench.ledger_mut().append(
                            "quota.sampled",
                            "runner",
                            sample.to_event_data(),
                        )?;
                    }
                }
                if let Some(reg) = self.providers.get_mut(provider) {
                    reg.last_idle_probe_at = Some(now);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn probe_all_providers_quota_idle(&mut self, now: DateTime<Utc>) -> Result<bool> {
        let names = self.provider_order.clone();
        let mut any_ok = false;
        let mut any_attempted = false;
        for name in names {
            if self.provider_busy_for_probe(&name) {
                continue;
            }
            any_attempted = true;
            if self.probe_provider_quota_idle(&name, now)? {
                any_ok = true;
            }
        }
        // If every provider is busy with a running codex/agy leg, don't deadlock reconciliation.
        Ok(any_ok || !any_attempted)
    }

    fn maybe_wake_providers(&mut self, now: DateTime<Utc>, report: &mut TickReport) -> Result<()> {
        let names = self.provider_order.clone();
        for provider in names {
            // Invoke 24h clean-window session limit recovery (`07-quota.md` §6).
            let prev_lim = self.pacer.provider(&provider).map(|rt| rt.session_limit);
            let new_lim = self.pacer.maybe_recover_session_limit(&provider, now);
            if new_lim.is_some() && new_lim != prev_lim {
                if let Some(ev) = self
                    .pacer
                    .provider(&provider)
                    .map(enriched_provider_changed_event)
                {
                    self.bench
                        .ledger_mut()
                        .append("provider.changed", "runner", ev)?;
                }
            }

            let should_wake = self
                .pacer
                .provider(&provider)
                .and_then(|rt| rt.state.until())
                .is_some_and(|until| now >= until);

            if should_wake {
                if self.provider_busy_for_probe(&provider) {
                    continue;
                }
                let fresh_samples = self
                    .providers
                    .get(&provider)
                    .and_then(|reg| reg.adapter.probe_quota().ok())
                    .unwrap_or_default();
                for row in &fresh_samples {
                    if row.used_fraction.is_some() {
                        let sample = hx_adapters::WindowSample::from_probe_row(row, None);
                        self.bench.ledger_mut().append(
                            "quota.sampled",
                            "runner",
                            sample.to_event_data(),
                        )?;
                    }
                }
                if !fresh_samples.is_empty() {
                    if let Some(reg) = self.providers.get_mut(&provider) {
                        reg.last_idle_probe_at = Some(now);
                    }
                }
                let outcome = self
                    .pacer
                    .try_wake_with_outcome(&provider, &fresh_samples, now);
                if let Some(wake) = outcome {
                    if wake.state_changed {
                        if let Some(ev) = self
                            .pacer
                            .provider(&provider)
                            .map(enriched_provider_changed_event)
                        {
                            self.bench
                                .ledger_mut()
                                .append("provider.changed", "runner", ev)?;
                        }
                    }
                    if matches!(wake.state, ProviderState::Open) {
                        self.alerts.resolve(AlertCode::ProvidersAllWaiting, None);
                        self.alerts
                            .resolve(AlertCode::LimitWithoutReset, Some(&provider));
                        self.alerts
                            .resolve(AlertCode::ThrottlePersists, Some(&provider));
                    } else if wake.alert.is_some()
                        || self
                            .pacer
                            .provider(&provider)
                            .is_some_and(|rt| rt.unknown_quota_streak >= 3)
                    {
                        let out = self.alerts.emit(
                            AlertCode::LimitWithoutReset,
                            Some(&provider),
                            now,
                            Some(self.bench.ledger_mut()),
                        )?;
                        if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                            report.emitted_alerts.push(AlertCode::LimitWithoutReset);
                        }
                    }
                }
            } else {
                // Periodic idle quota probe (every 30 min when no leg running on this provider).
                let any_running = self
                    .active_legs
                    .values()
                    .any(|l| l.provider == provider && l.state != LegStateKind::Waiting);
                let last_probe = self
                    .providers
                    .get(&provider)
                    .and_then(|reg| reg.last_idle_probe_at);
                let due = last_probe
                    .is_none_or(|t| (now - t).num_seconds() >= self.config.idle_probe_secs);
                if !any_running && due && self.net_probe.is_online() {
                    let _ = self.probe_provider_quota_idle(&provider, now);
                }
            }
        }
        Ok(())
    }

    fn check_lease_ending_alert(
        &mut self,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let lease_exp = self.read_lease_expires_at()?;
        let open_qs: i64 = self
            .bench
            .ledger()
            .connection()
            .query_row(
                "SELECT COUNT(1) FROM question WHERE state IN ('open', 'active', 'waiting')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if let Some(exp) = lease_exp {
            let rem = (exp - now).num_seconds();
            if open_qs > 0 && rem > 0 && rem <= 3600 {
                let out = self.alerts.emit(
                    AlertCode::LeaseEnding,
                    None,
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::LeaseEnding);
                }
            } else {
                self.alerts.resolve(AlertCode::LeaseEnding, None);
            }
        }
        Ok(())
    }

    fn maybe_emit_heartbeat(&mut self, now: DateTime<Utc>) -> Result<bool> {
        let hour = now.hour();
        if !self.config.heartbeat_config.fixed_hours_utc.contains(&hour) {
            return Ok(false);
        }
        let slot = now
            .date_naive()
            .and_hms_opt(hour, 0, 0)
            .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
        let Some(slot_dt) = slot else {
            return Ok(false);
        };
        if self.last_heartbeat_slot == Some(slot_dt) {
            return Ok(false);
        }
        let legs_running = self
            .active_legs
            .values()
            .filter(|l| l.state != LegStateKind::Waiting)
            .count();
        let jobs_queued = self
            .bench
            .state()
            .jobs
            .values()
            .filter(|j| {
                matches!(
                    j.state,
                    JobState::Queued | JobState::Ready | JobState::Running
                )
            })
            .count();
        let alerts_undelivered = self.alerts.undelivered_count();
        emit_heartbeat(
            self.bench.ledger_mut(),
            &self.run_id,
            HeartbeatCounts {
                legs_running,
                jobs_queued,
                alerts_undelivered,
            },
            true,
        )?;
        self.last_heartbeat_slot = Some(slot_dt);
        Ok(true)
    }

    /// Advances queued/ready/running evaluator jobs, monitors foreign evaluator occupancy (M1-T01o),
    /// and enforces D21 null-history drift freeze (M1-T01q).
    fn advance_evaluator_jobs(
        &mut self,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<usize> {
        // Check D21 null freeze state.
        let eval_id = self.config.evaluator_id.clone();
        if self.bench.check_null_freeze_now(&eval_id)? {
            let out = self.alerts.emit(
                AlertCode::AcceptancesFrozen,
                None,
                now,
                Some(self.bench.ledger_mut()),
            )?;
            if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                report.emitted_alerts.push(AlertCode::AcceptancesFrozen);
            }
        } else {
            self.alerts.resolve(AlertCode::AcceptancesFrozen, None);
        }

        // Check foreign device holder (never signal or kill foreign processes! M0-T09, M1-T01o).
        let file_probe = self.config.device_file.as_ref().map(|df| FileDeviceProbe {
            device_file: df.clone(),
            foreign_pid_file: self.config.foreign_pid_file.clone(),
        });
        let probe_ref: Option<&dyn DeviceProbe> =
            file_probe.as_ref().map(|p| p as &dyn DeviceProbe);
        let device_foreign = match self.eval_agent.device(probe_ref) {
            Ok(dev) => dev.state == DeviceState::Busy,
            Err(_) => false,
        };

        if device_foreign {
            let since = *self.foreign_held_since.get_or_insert(now);
            if (now - since).num_seconds() >= self.config.evaluator_held_alert_secs {
                let out = self.alerts.emit(
                    AlertCode::EvaluatorHeld,
                    None,
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::EvaluatorHeld);
                }
            }
            return Ok(0);
        } else {
            self.foreign_held_since = None;
            self.alerts.resolve(AlertCode::EvaluatorHeld, None);
        }

        let mut advanced = 0usize;

        // 1. Poll any currently running jobs on the evaluator.
        let running_ids: Vec<String> = self
            .bench
            .state()
            .jobs
            .values()
            .filter(|j| j.state == JobState::Running)
            .map(|j| j.id.clone())
            .collect();
        for job_id in running_ids {
            if let Ok(st) = self.eval_agent.status(&job_id) {
                if st.status == EvalJobStatus::Finished {
                    let job = self.bench.collect_finished_job(&job_id, &self.eval_agent)?;
                    advanced += 1;
                    self.on_job_completed(&job.series, now, report)?;
                }
            }
        }

        if std::mem::take(&mut self.has_idle_series) {
            self.resume_idle_series(now, report)?;
        }

        // 2. Build/check any queued jobs.
        let queued_ids: Vec<String> = self
            .bench
            .state()
            .jobs
            .values()
            .filter(|j| j.state == JobState::Queued)
            .map(|j| j.id.clone())
            .collect();
        for job_id in queued_ids {
            let checked = self
                .bench
                .build_and_check_unless_busy(&job_id, &self.eval_agent)?;
            if checked.state == JobState::Queued {
                continue;
            }
            advanced += 1;
            if checked.state == JobState::Refused {
                self.notify_leg_series_refused(
                    &checked.series,
                    checked.refusal.map(|r| r.as_str()).unwrap_or("refused"),
                    checked.detail.as_deref().unwrap_or("job refused"),
                )?;
            }
        }

        // 3. Dispatch highest-priority ready job if no job is currently running.
        let any_running = self
            .bench
            .state()
            .jobs
            .values()
            .any(|j| j.state == JobState::Running);
        if !any_running {
            let next_id = self.bench.next_ready_job(now).map(|j| j.id.clone());
            if let Some(next_id) = next_id {
                let job = self
                    .bench
                    .dispatch_ready_job_detached(&next_id, &self.eval_agent)?;
                advanced += 1;
                if job.state == JobState::Running {
                    // Check immediately if fast local toy job already finished.
                    if let Ok(st) = self.eval_agent.status(&job.id) {
                        if st.status == EvalJobStatus::Finished {
                            let done =
                                self.bench.collect_finished_job(&job.id, &self.eval_agent)?;
                            self.on_job_completed(&done.series, now, report)?;
                        }
                    }
                } else {
                    self.notify_if_ended(&job.series)?;
                }
            }
        }

        Ok(advanced)
    }

    /// Moves on each measure that waits for nothing: its last job ended while no loop was there to
    /// read it (a stop, a crash, a fault), so no next job was asked for and no verdict was given.
    fn resume_idle_series(&mut self, now: DateTime<Utc>, report: &mut TickReport) -> Result<()> {
        let is_measure = |s: &&SeriesRecord| {
            matches!(s.use_kind, BuildUse::Candidate | BuildUse::Ceiling)
                && !s.ungated
                && s.ended.is_none()
                && s.consecutive_voids < 2
        };
        let series: Vec<SeriesRecord> = self
            .bench
            .state()
            .series
            .values()
            .filter(is_measure)
            .cloned()
            .collect();
        for s in series {
            let (done, in_flight) = self.count_jobs(&s.id);
            if done == 0 || in_flight > 0 {
                continue;
            }
            let (has_ended, has_look): (bool, bool) = self
                .bench
                .ledger()
                .connection()
                .query_row(
                    "SELECT COALESCE(MAX(outcome <> 'continue'), 0), \
                            COALESCE(MAX(jobs_used = ?2), 0) FROM verdict WHERE series = ?1",
                    params![s.id, done as i64],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let is_ceiling = s.use_kind == BuildUse::Ceiling;
            if has_ended || (is_ceiling && self.has_price(&s.id)?) {
                continue;
            }
            if is_ceiling || done == 1 || (matches!(done, 2 | 4 | 8) && !has_look) {
                self.on_job_completed(&s.id, now, report)?;
            } else {
                self.queue_to_next_look(&s.id);
            }
        }
        Ok(())
    }

    /// The jobs of a series that are done, and those that wait or run.
    fn count_jobs(&self, series_id: &str) -> (usize, usize) {
        let jobs = self.bench.state().jobs.values();
        let states = jobs.filter(|j| j.series == series_id).map(|j| j.state);
        states.fold((0, 0), |(done, in_flight), state| match state {
            JobState::Done => (done + 1, in_flight),
            state if state.is_terminal() => (done, in_flight),
            _ => (done, in_flight + 1),
        })
    }

    /// Queues the jobs that a series lacks to its next look, at 4 or 8.
    fn queue_to_next_look(&mut self, series_id: &str) {
        let (done, in_flight) = self.count_jobs(series_id);
        let next_look: usize = if done < 4 { 4 } else { 8 };
        for _ in 0..next_look.saturating_sub(done + in_flight) {
            let _ = self.bench.queue_followup_job(series_id, 2);
        }
    }

    fn has_price(&self, series_id: &str) -> Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM claim c, json_each(c.evidence) e \
                   WHERE c.kind = 'price' AND e.value = ?1)";
        let ledger = self.bench.ledger();
        let found = ledger
            .connection()
            .query_row(sql, [series_id], |r| r.get(0));
        found.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
    }

    /// Tells the leg that its measure ended without a verdict, and why.
    fn notify_if_ended(&mut self, series_id: &str) -> Result<()> {
        let series = self.bench.state().series.get(series_id);
        let Some(ended) = series.and_then(|s| s.ended.clone()) else {
            return Ok(());
        };
        let (reason, detail) = ended.split_once(": ").unwrap_or(("refused", &ended));
        self.notify_leg_series_refused(series_id, reason, detail)
    }

    fn on_job_completed(
        &mut self,
        series_id: &str,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let Some(series) = self.bench.state().series.get(series_id).cloned() else {
            return Ok(());
        };
        let (done_count, _) = self.count_jobs(series_id);
        if series.ended.is_some() {
            return self.notify_if_ended(series_id);
        }

        // Check null freeze after every completed job (D21, M1-T01q).
        if self.bench.check_null_freeze_now(&series.evaluator_id)? {
            let out = self.alerts.emit(
                AlertCode::AcceptancesFrozen,
                None,
                now,
                Some(self.bench.ledger_mut()),
            )?;
            if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                report.emitted_alerts.push(AlertCode::AcceptancesFrozen);
            }
            return Ok(());
        }

        match series.use_kind {
            BuildUse::Candidate | BuildUse::Stack | BuildUse::Release => {
                if matches!(done_count, 2 | 4 | 8) {
                    if let Some(ev) = self.bench.evaluate_series_look(series_id)? {
                        let outcome = ev.verdict.outcome.as_str().to_string();
                        let terminal = ev.verdict.outcome.is_terminal();

                        // Update inbox answer if a leg requested this series.
                        self.update_leg_inbox_with_verdict(series_id, &ev)?;

                        if terminal {
                            // Lift embargo on cards/claims tied to this series (D26 / M2-T03b).
                            let _ =
                                lift_embargo_on_verdict(self.bench.ledger_mut(), series_id, &ev.id);
                            if let Some(ref qid) = series.question {
                                // Write closure on `level` or `worse` (D9, Spec 05 §7.2).
                                if matches!(outcome.as_str(), "level" | "worse") {
                                    self.write_verdict_closure(series_id, &ev)?;
                                }
                                self.notify_verdict_on_question(qid, &ev.id, &outcome)?;
                            }
                        } else if done_count < 8 {
                            self.queue_to_next_look(series_id);
                        }
                    } else {
                        self.notify_if_ended(series_id)?;
                    }
                } else if done_count == 1 {
                    // Queue 2nd job for first look (2 jobs).
                    if self.count_jobs(series_id).1 == 0 {
                        let _ = self.bench.queue_followup_job(series_id, 5);
                    }
                }
            }
            BuildUse::Ceiling => {
                if done_count == 1 {
                    let _ = self.bench.queue_followup_job(series_id, 4);
                } else if done_count >= 2 {
                    if !self.has_price(series_id)? && self.bench.record_price(series_id)?.is_none()
                    {
                        return self.notify_if_ended(series_id);
                    }
                    // Price complete -> wake any parked leg waiting on this series.
                    if let Some(ref qid) = series.question {
                        self.notify_verdict_on_question(qid, series_id, "priced")?;
                    }
                }
            }
            BuildUse::Trace => {
                if let Some(ref qid) = series.question {
                    self.notify_verdict_on_question(qid, series_id, "traced")?;
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn write_verdict_closure(
        &mut self,
        series_id: &str,
        ev: &crate::bench::EvaluatedVerdict,
    ) -> Result<()> {
        let Some(series) = self.bench.state().series.get(series_id).cloned() else {
            return Ok(());
        };
        let base_id = self
            .bench
            .state()
            .base_ids
            .get(&series.base_commit)
            .cloned()
            .unwrap_or_else(|| "b1".to_string());
        let cid = self.bench.ledger().next_id("c")?;
        let sw = series
            .switch
            .clone()
            .unwrap_or_else(|| series_id.to_string());
        let form = format!("series {series_id} switch {sw}");
        let scope = format!("form {sw} on base {base_id}");
        let outcome = ev.verdict.outcome.as_str();
        // What the leg said the form does, so that others read more than a number.
        let reason = match self.note_of_series(&series)? {
            Some(note) => format!("verdict {} ({outcome}); the leg's note: {note}", ev.id),
            None => format!("verdict {} ({outcome})", ev.id),
        };
        self.bench.ledger_mut().append(
            "claim.added",
            "runner",
            json!({
                "id": cid,
                "kind": "closure",
                "statement": format!("Form {sw} was measured {outcome} on {base_id}"),
                "origin": "derived",
                "evidence": [ev.id],
                "base": base_id,
                "scope": scope,
                "class": "private",
                "form": form,
                "reason": reason,
                "verdict": ev.id,
            }),
        )?;
        Ok(())
    }

    /// The `note` of the `measure` request behind a series: one line, without a bracket that a brief
    /// could take for a citation. None for a sealed question, because a closure is only private.
    fn note_of_series(&self, series: &SeriesRecord) -> Result<Option<String>> {
        let (Some(leg), Some(question)) = (&series.leg, &series.question) else {
            return Ok(None);
        };
        let ledger = self.bench.ledger();
        if query_question_sealed_to(ledger, question)?.is_some() {
            return Ok(None);
        }
        let jobs = &self.bench.state().jobs;
        let mut notes: BTreeMap<String, String> = BTreeMap::new();
        let mut note = None;
        for ev in ledger.all_events()? {
            let text = |v: &Value| v.as_str().map(str::to_string);
            if text(&ev.data["leg"]).as_ref() != Some(leg) {
                continue;
            }
            let Some(request) = text(&ev.data["request"]) else {
                continue;
            };
            if ev.event_type == "request.received" {
                if let Some(said) = text(&ev.data["body"]["note"]) {
                    notes.insert(request, said);
                }
            } else if ev.event_type == "request.answered" {
                let job = text(&ev.data["answer"]["job"]).and_then(|j| jobs.get(&j));
                if job.is_some_and(|j| j.series == series.id) {
                    note = notes.get(&request).cloned();
                }
            }
        }
        // Whole words only: a cut number would be another number.
        let mut line = String::new();
        for word in note.unwrap_or_default().split_whitespace() {
            if line.len() + word.len() >= MAX_NOTE_IN_CLOSURE {
                break;
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        Ok(Some(line.replace('[', "(").replace(']', ")")).filter(|l| !l.is_empty()))
    }

    fn update_leg_inbox_with_verdict(
        &mut self,
        series_id: &str,
        ev: &crate::bench::EvaluatedVerdict,
    ) -> Result<()> {
        let target: Option<(String, String, PathBuf)> = self.active_legs.values().find_map(|leg| {
            leg.pending_requests
                .get(series_id)
                .map(|req_id| (leg.leg_id.clone(), req_id.clone(), leg.clone_dir.clone()))
        });
        if let Some((leg_id, req_id, clone_dir)) = target {
            let terminal = ev.verdict.outcome.is_terminal();
            let mut ans =
                FileDropAnswer::empty(&req_id, if terminal { "done" } else { "queued" }, terminal);
            ans.outcome = Some(ev.verdict.outcome.as_str().to_string());
            ans.mean = ev.verdict.mean;
            ans.se = ev.verdict.se;
            ans.jobs_used = Some(ev.verdict.jobs.len() as u32);
            ans.verdict = Some(ev.id.clone());
            let _ =
                update_request_answer(self.bench.ledger_mut(), &clone_dir, &leg_id, &req_id, &ans);
        }
        Ok(())
    }

    fn notify_leg_series_refused(
        &mut self,
        series_id: &str,
        reason: &str,
        detail: &str,
    ) -> Result<()> {
        let target: Option<(String, String, PathBuf)> = self.active_legs.values().find_map(|leg| {
            leg.pending_requests
                .get(series_id)
                .map(|req_id| (leg.leg_id.clone(), req_id.clone(), leg.clone_dir.clone()))
        });
        if let Some((leg_id, req_id, clone_dir)) = target {
            let ans = FileDropAnswer::refused(&req_id, reason, detail);
            let _ =
                update_request_answer(self.bench.ledger_mut(), &clone_dir, &leg_id, &req_id, &ans);
        }
        Ok(())
    }

    /// Processes every active leg's file-drop `outbox/`, enforces tamper / verdict-grace / ceiling /
    /// silence (`HUNG`) rules, and finalizes any exited leg processes.
    fn collect_active_legs(
        &mut self,
        now: DateTime<Utc>,
        now_mono: StdDuration,
        suppress_hung_checks: bool,
        report: &mut TickReport,
    ) -> Result<()> {
        let editable = self.bench.pack().editable.clone();
        let blind_spots: Vec<String> = self
            .bench
            .pack()
            .blind_spot
            .iter()
            .map(|b| b.id.clone())
            .collect();
        let repo = self.config.repo_dir.clone();

        let leg_ids: Vec<String> = self.active_legs.keys().cloned().collect();
        for lid in leg_ids {
            // 1. Process leg outbox (only if not waiting).
            let ctx_opt = self.active_legs.get(&lid).and_then(|leg| {
                if leg.state == LegStateKind::Waiting {
                    return None;
                }
                let stale_price = leg.question_kind == "build"
                    && verify_question_price_not_stale(self.bench.ledger(), &leg.question_id)
                        .ok()
                        .is_some_and(|r| r.is_err());
                let (q_closed, q_allowance) = self
                    .bench
                    .ledger()
                    .connection()
                    .query_row(
                        "SELECT state, card_allowance FROM question WHERE id = ?1",
                        [&leg.question_id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .map(|(st, allow)| (st == "closed", allow.max(0) as u32))
                    .unwrap_or((false, 3));
                // Honor D27 `can_request_card` from scheduler: non-card lanes get allowance 0.
                let card_allowance = if leg.can_request_card { q_allowance } else { 0 };
                Some(LegFileDropContext {
                    leg_id: leg.leg_id.clone(),
                    question_id: leg.question_id.clone(),
                    question_class: leg.question_class.clone(),
                    sealed_to: leg.sealed_to.clone(),
                    leg_family: leg.family.clone(),
                    vendor_clearance: leg.vendor_clearance.as_str().to_string(),
                    base_id: leg.base_id.clone(),
                    base_commit: leg.base_commit.clone(),
                    card_allowance,
                    clone_dir: leg.clone_dir.clone(),
                    question_closed: q_closed,
                    stale_price,
                })
            });

            if let Some(ctx) = ctx_opt {
                let next_job_seq_hint = self.bench.state().next_job_seq;
                let (processed, pending_measures, pending_checks) = {
                    let mut proc = FileDropProcessor::new(BenchMeasureQueue::new(
                        &mut self.measure_dedup,
                        next_job_seq_hint,
                    ));
                    let processed = proc.process_outbox(
                        &ctx,
                        &repo,
                        &editable,
                        &blind_spots,
                        self.bench.ledger_mut(),
                    )?;
                    let pm = std::mem::take(&mut proc.hooks_mut().pending_measures);
                    let pc = std::mem::take(&mut proc.hooks_mut().pending_checks);
                    (processed, pm, pc)
                };

                for (leg_id, req_id, commit) in pending_checks {
                    self.submit_leg_check_to_bench(&leg_id, &req_id, &commit)?;
                }

                for (leg_id, req_id, commit, provisional_job_id, req) in pending_measures {
                    self.submit_leg_measure_to_bench(
                        &leg_id,
                        &req_id,
                        &commit,
                        &provisional_job_id,
                        &req,
                    )?;
                }

                for item in processed {
                    if let Some(leg) = self.active_legs.get_mut(&lid) {
                        leg.last_activity_at = now;
                        leg.last_activity_mono = now_mono;
                        if let Some(ref c) = item.answer.commit {
                            leg.last_commit = Some(c.clone());
                        }
                    }

                    // Tamper check: symlink or write targeting ledger/protocol outside clone (M1-T01s).
                    if item.answer.status == "refused"
                        && item.answer.reason.as_deref() == Some("path")
                        && item.answer.detail.as_deref().is_some_and(|d| {
                            d.contains("symlink") || d.contains("ledger") || d.contains("protocol")
                        })
                    {
                        self.handle_leg_tamper(&lid, now, report)?;
                        continue;
                    }

                    if item.verb.as_deref() == Some("done") && item.answer.status == "done" {
                        if item.answer.parked == Some(true) {
                            let waiting_for = self
                                .active_legs
                                .get(&lid)
                                .map(|l| l.pending_requests.keys().cloned().collect())
                                .unwrap_or_default();
                            self.park_leg(&lid, waiting_for)?;
                        } else if let Some(leg) = self.active_legs.get_mut(&lid) {
                            leg.done_accepted = true;
                        }
                    }
                }
            }

            // Re-check if leg is still active (might have been ended by tamper check).
            let Some(leg_state) = self.active_legs.get(&lid).map(|l| l.state) else {
                continue;
            };
            if leg_state == LegStateKind::Waiting {
                // Parked leg: holds no slot, ceiling clock stopped, NEVER marked HUNG (M1-T01f/o)!
                continue;
            }

            // 2. Check stream activity and process liveness (reaping via `adapter.try_wait`).
            let (raw_stdout, last_stream_bytes) = {
                let leg = &self.active_legs[&lid];
                (leg.handle.raw_stdout.clone(), leg.last_stream_bytes)
            };

            let current_bytes = fs::metadata(&raw_stdout).map(|m| m.len()).unwrap_or(0);
            if current_bytes > last_stream_bytes {
                if let Some(leg) = self.active_legs.get_mut(&lid) {
                    leg.last_stream_bytes = current_bytes;
                    leg.last_activity_at = now;
                    leg.last_activity_mono = now_mono;
                    if leg.state == LegStateKind::Starting {
                        leg.state = LegStateKind::Running;
                        let _ = self.bench.ledger_mut().append(
                            "leg.changed",
                            "runner",
                            json!({"id": leg.leg_id, "state": "running"}),
                        );
                    }
                }
            }

            // 3. If process exited (reaped via `adapter.try_wait`) -> finalize leg (or run one continuation on NO_ARTIFACT).
            let exited = {
                let leg = self.active_legs.get_mut(&lid).unwrap();
                if leg.handle.exit_code.is_some() || leg.handle.signal.is_some() {
                    true
                } else {
                    let reg = self.providers.get(&leg.provider).ok_or_else(|| {
                        BenchError::InvalidJob(format!("missing provider '{}'", leg.provider))
                    })?;
                    match reg.adapter.try_wait(&mut leg.handle) {
                        Ok(b) => b,
                        Err(hx_adapters::AdapterError::Io(ref e))
                            if e.raw_os_error() == Some(10) =>
                        {
                            if leg.handle.exit_code.is_none() && leg.handle.signal.is_none() {
                                leg.handle.signal = Some(9);
                                leg.handle.exit_code = Some(137);
                            }
                            true
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            };
            if exited {
                self.finalize_exited_leg(&lid, now, report)?;
                continue;
            }

            // 4. Process is still alive -> check verdict stop grace, hard ceiling, silence (HUNG), auto-snapshot.
            //    Uses monotonic elapsed time and honors `suppress_hung_checks` so host sleep / clock
            //    jumps NEVER falsely kill running legs as `HUNG` or `Ceiling` (M1-T01n)!
            let (verdict_due, ceiling_due, hung_due, auto_snap_due) = {
                let leg = &self.active_legs[&lid];
                let verdict_due = leg.verdict_decisive_at.is_some_and(|vt| {
                    (now - vt).num_seconds() >= self.config.verdict_stop_grace_secs
                });
                let ceiling_due = !suppress_hung_checks
                    && !self.host_faults.leases_suspended()
                    && leg_elapsed_agent_secs_mono(leg, now_mono)
                        >= self.config.leg_ceiling_secs as f64;
                let silent_dur = now_mono.saturating_sub(leg.last_activity_mono);
                let hung_due = !suppress_hung_checks
                    && self.host_faults.should_mark_leg_hung(
                        silent_dur,
                        StdDuration::from_secs(self.config.hung_timeout_secs.max(1) as u64),
                    );
                let auto_snap_due = (now - leg.last_auto_snapshot_at).num_seconds()
                    >= self.config.auto_snapshot_secs;
                (verdict_due, ceiling_due, hung_due, auto_snap_due)
            };

            if verdict_due {
                if let Some(leg) = self.active_legs.get_mut(&lid) {
                    if let Some(reg) = self.providers.get(&leg.provider) {
                        let _ = reg.adapter.stop(&mut leg.handle, StopReason::Verdict);
                    }
                }
                self.finalize_exited_leg(&lid, now, report)?;
            } else if ceiling_due {
                if let Some(leg) = self.active_legs.get_mut(&lid) {
                    if let Some(reg) = self.providers.get(&leg.provider) {
                        let _ = reg.adapter.stop(&mut leg.handle, StopReason::Ceiling);
                    }
                }
                self.finalize_exited_leg(&lid, now, report)?;
            } else if hung_due {
                if let Some(leg) = self.active_legs.get_mut(&lid) {
                    if let Some(reg) = self.providers.get(&leg.provider) {
                        let _ = reg.adapter.stop(&mut leg.handle, StopReason::Hung);
                    }
                }
                self.finalize_exited_leg(&lid, now, report)?;
            } else if auto_snap_due {
                let (clone_dir, base_commit) = {
                    let leg = &self.active_legs[&lid];
                    (leg.clone_dir.clone(), leg.base_commit.clone())
                };
                if clone_dir.exists() {
                    if let Ok(SnapshotOutcome::Committed { commit, .. }) = snapshot_and_commit(
                        &repo,
                        &clone_dir,
                        &lid,
                        &base_commit,
                        &editable,
                        SnapshotCause::Auto,
                        Some(self.bench.ledger_mut()),
                        None,
                    ) {
                        if let Some(leg) = self.active_legs.get_mut(&lid) {
                            leg.last_commit = Some(commit);
                            leg.last_auto_snapshot_at = now;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn base_artifact_for_leg(&self, base_id: &str) -> Result<String> {
        if !base_id.is_empty() {
            if let Some(art) = self
                .bench
                .ledger()
                .connection()
                .query_row("SELECT artifact FROM base WHERE id = ?1", [base_id], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            {
                return Ok(art);
            }
        }
        Ok(self
            .bench
            .ledger()
            .latest_base()?
            .map(|b| b.2)
            .unwrap_or_default())
    }

    /// Drains a leg's `./ask check` request via `BenchService` (build + exactness check only),
    /// updates `inbox/<req_id>.json` with the final result, and removes the check-only `Ready` job
    /// so it is never dispatched as a timed evaluator run.
    fn submit_leg_check_to_bench(
        &mut self,
        leg_id: &str,
        req_id: &str,
        commit: &str,
    ) -> Result<()> {
        let Some((question_id, base_id, base_commit, clone_dir)) =
            self.active_legs.get(leg_id).map(|l| {
                (
                    l.question_id.clone(),
                    l.base_id.clone(),
                    l.base_commit.clone(),
                    l.clone_dir.clone(),
                )
            })
        else {
            return Ok(());
        };
        let base_art = self.base_artifact_for_leg(&base_id)?;
        let mreq = MeasureRequest {
            commit_hash: commit.to_string(),
            base_commit,
            base_artifact: base_art,
            base_expected_path: Some("base".to_string()),
            use_kind: BuildUse::Candidate,
            priority: 6,
            evaluator_id: self.config.evaluator_id.clone(),
            switch: None,
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: Some(question_id),
            leg: Some(leg_id.to_string()),
            device_file: self.config.device_file.clone(),
            foreign_pid_file: self.config.foreign_pid_file.clone(),
            poll_interval_ms: self.config.poll_interval_ms,
        };
        // A check gives no verdict, so it needs no locked judge.
        let job = self.bench.submit_ungated(mreq)?;
        let checked = if job.state == JobState::Refused {
            job
        } else {
            self.bench
                .build_and_check_unless_busy(&job.id, &self.eval_agent)?
        };

        let answer = if checked.state == JobState::Ready {
            let art_hash = self
                .bench
                .state()
                .series
                .get(&checked.series)
                .and_then(|s| s.artifact.clone());
            // Remove check-only Ready job so `advance_evaluator_jobs` does not run it timed.
            self.forget_check(&checked.id)?;
            let mut ans = FileDropAnswer::empty(req_id, "done", true);
            ans.commit = Some(commit.to_string());
            ans.artifact = art_hash;
            ans.exact = Some(true);
            ans
        } else if checked.state == JobState::Queued {
            self.forget_check(&checked.id)?;
            let detail = "another program uses the evaluator; ask again later";
            let mut ans = FileDropAnswer::refused(req_id, "evaluator_busy", detail);
            ans.commit = Some(commit.to_string());
            ans
        } else {
            let reason = checked
                .refusal
                .map(|r| r.as_str())
                .unwrap_or("check_failed");
            let detail = checked
                .detail
                .as_deref()
                .unwrap_or("build or exactness check failed");
            let mut ans = FileDropAnswer::refused(req_id, reason, detail);
            ans.commit = Some(commit.to_string());
            ans.exact = Some(false);
            ans
        };
        let _ = update_request_answer(self.bench.ledger_mut(), &clone_dir, leg_id, req_id, &answer);
        Ok(())
    }

    fn forget_check(&mut self, job_id: &str) -> Result<()> {
        sync_bench_state(&mut self.bench, &self.config.repo_dir, |st| {
            st.jobs.remove(job_id);
        })
    }

    fn submit_leg_measure_to_bench(
        &mut self,
        leg_id: &str,
        req_id: &str,
        commit: &str,
        provisional_job_id: &str,
        req: &FileDropRequest,
    ) -> Result<()> {
        let Some((question_id, base_id, base_commit, clone_dir, leg_priority)) =
            self.active_legs.get(leg_id).map(|l| {
                (
                    l.question_id.clone(),
                    l.base_id.clone(),
                    l.base_commit.clone(),
                    l.clone_dir.clone(),
                    l.card_priority,
                )
            })
        else {
            return Ok(());
        };
        let base_art = self.base_artifact_for_leg(&base_id)?;
        let use_kind = match req.kind.as_deref() {
            Some("ceiling") => BuildUse::Ceiling,
            Some("trace") => BuildUse::Trace,
            _ => BuildUse::Candidate,
        };
        let priority = match use_kind {
            BuildUse::Ceiling | BuildUse::Trace => 4,
            _ => leg_priority.clamp(1, 6),
        };
        let mreq = MeasureRequest {
            commit_hash: commit.to_string(),
            base_commit,
            base_artifact: base_art,
            base_expected_path: Some("base".to_string()),
            use_kind,
            priority,
            evaluator_id: self.config.evaluator_id.clone(),
            switch: req.switch.clone(),
            force_check: false,
            removes: req.removes.clone(),
            blind_spot: req.blind_spot.clone(),
            trace_counter: if use_kind == BuildUse::Trace {
                self.bench.pack().counters.standing.first().cloned()
            } else {
                None
            },
            question: Some(question_id),
            leg: Some(leg_id.to_string()),
            device_file: self.config.device_file.clone(),
            foreign_pid_file: self.config.foreign_pid_file.clone(),
            poll_interval_ms: self.config.poll_interval_ms,
        };
        let job = self.bench.submit_measure(mreq)?;
        let dedup_key = (base_id, commit.to_string());

        if job.state == JobState::Refused {
            // Remove refused commit from dedup map and IMMEDIATELY update `inbox/<req_id>.json`
            // as final `refused` so `one_at_a_time` never wedges permanently!
            self.measure_dedup.remove(&dedup_key);
            let reason = job.refusal.map(|r| r.as_str()).unwrap_or("refused");
            let detail = job.detail.as_deref().unwrap_or("measure request refused");
            let mut ans = FileDropAnswer::refused(req_id, reason, detail);
            ans.job = Some(job.id.clone());
            ans.commit = Some(commit.to_string());
            let _ =
                update_request_answer(self.bench.ledger_mut(), &clone_dir, leg_id, req_id, &ans);
            return Ok(());
        }

        // Keep dedup map and `inbox/<req_id>.json` aligned with the real BenchService job ID.
        self.measure_dedup.insert(dedup_key, job.id.clone());
        if job.id != provisional_job_id {
            let mut ans = FileDropAnswer::empty(req_id, "queued", false);
            ans.job = Some(job.id.clone());
            ans.commit = Some(commit.to_string());
            let _ =
                update_request_answer(self.bench.ledger_mut(), &clone_dir, leg_id, req_id, &ans);
        }
        if let Some(leg) = self.active_legs.get_mut(leg_id) {
            leg.pending_requests
                .insert(job.series.clone(), req_id.to_string());
        }
        Ok(())
    }

    /// Ends a leg immediately on tamper detection and emits `leg_tampered` alert (M1-T01s).
    pub fn handle_leg_tamper(
        &mut self,
        leg_id: &str,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        if let Some(mut leg) = self.active_legs.remove(leg_id) {
            if self.d17_leg_id.as_deref() == Some(leg.leg_id.as_str()) {
                self.d17_leg_id = None;
            }
            if let Some(reg) = self.providers.get(&leg.provider) {
                let _ = reg.adapter.stop(&mut leg.handle, StopReason::OwnerStop);
            }
            let agent_secs = leg_elapsed_agent_secs_mono(&leg, self.host_clock.monotonic_now());
            self.bench.ledger_mut().append(
                "leg.ended",
                "runner",
                json!({
                    "id": leg.leg_id,
                    "state": "lost",
                    "end_class": "ERROR",
                    "agent_seconds": agent_secs,
                }),
            )?;
            self.remove_pid_record(&leg.leg_id);
            self.bench.ledger_mut().append(
                "question.changed",
                "runner",
                json!({
                    "id": leg.question_id,
                    "state": "blocked",
                    "reason": "leg_tampered",
                }),
            )?;
            let out = self.alerts.emit(
                AlertCode::LegTampered,
                Some(&leg.leg_id),
                now,
                Some(self.bench.ledger_mut()),
            )?;
            if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                report.emitted_alerts.push(AlertCode::LegTampered);
            }
            report.finalized_legs.push((leg.leg_id, EndClass::Error));
        }
        Ok(())
    }

    /// Finalizes a leg whose process exited (or was stopped by the supervisor).
    fn finalize_exited_leg(
        &mut self,
        leg_id: &str,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let Some(mut leg) = self.active_legs.remove(leg_id) else {
            return Ok(());
        };
        if self.d17_leg_id.as_deref() == Some(leg.leg_id.as_str()) {
            self.d17_leg_id = None;
        }

        // Ensure process group is fully gone.
        if is_process_group_alive(leg.handle.pgid) {
            let _ = stop_process_group(
                leg.handle.pgid,
                StdDuration::from_millis(self.config.stop_sigterm_grace_ms),
            );
        }

        // Parse normalised events & capture raw stream blobs.
        let parsed = self
            .providers
            .get(&leg.provider)
            .ok_or_else(|| BenchError::InvalidJob(format!("missing provider '{}'", leg.provider)))?
            .adapter
            .events(&leg.handle)?;
        if let Some(ref sid) = parsed.session_id {
            leg.handle.session = Some(sid.clone());
        }
        let normal_jsonl = parsed.to_jsonl()?;
        let stream_hash = self.bench.ledger().store_blob(normal_jsonl.as_bytes())?;
        let raw_bytes = fs::read(&leg.handle.raw_stdout).unwrap_or_default();
        let raw_hash = self.bench.ledger().store_blob(&raw_bytes)?;

        // Snapshot clone on leg end (`01-architecture.md` §6, D7).
        let editable = self.bench.pack().editable.clone();
        let repo = self.config.repo_dir.clone();
        if leg.clone_dir.exists() {
            if let Ok(SnapshotOutcome::Committed { commit, .. }) = snapshot_and_commit(
                &repo,
                &leg.clone_dir,
                &leg.leg_id,
                &leg.base_commit,
                &editable,
                SnapshotCause::End,
                Some(self.bench.ledger_mut()),
                None,
            ) {
                leg.last_commit = Some(commit);
            }
        }

        // Validate `result.json` + commit existence (D31: exit code is NEVER proof of work!).
        let result_path = leg.clone_dir.join("result.json");
        let (validated_result, result_hash) = if result_path.exists() {
            let raw_res = fs::read_to_string(&result_path).unwrap_or_default();
            match validate_result_json(self.bench.ledger(), &leg.question_id, &raw_res) {
                Ok(parsed_res) => {
                    let commit_ok = parsed_res.commit == "last"
                        || parsed_res.commit == leg.base_commit
                        || verify_commit_exists(&repo, &parsed_res.commit);
                    if commit_ok {
                        let rh = self.bench.ledger().store_blob(raw_res.as_bytes())?;
                        (Some(parsed_res), Some(rh))
                    } else {
                        (None, None)
                    }
                }
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

        let artifact_valid = validated_result.is_some();

        // Probe quota after leg (07-quota.md §2.2 & M1-08), skipping concurrent codex/agy probes
        // if another leg is still running on that provider.
        let quota_after = if self.provider_busy_for_probe(&leg.provider) {
            Vec::new()
        } else {
            self.providers
                .get(&leg.provider)
                .and_then(|reg| reg.adapter.probe_quota().ok())
                .unwrap_or_default()
        };
        if !quota_after.is_empty() {
            if let Some(reg) = self.providers.get_mut(&leg.provider) {
                reg.last_idle_probe_at = Some(now);
            }
        }
        for row in &quota_after {
            let (sample, _) = self
                .pacer
                .record_sample(row, Some(leg.leg_id.clone()), false);
            if sample.used.is_some() {
                self.bench.ledger_mut().append(
                    "quota.sampled",
                    "runner",
                    sample.to_event_data(),
                )?;
            }
        }

        // Classify outcome using the adapter's pure classifier (Spec 06 §3.2).
        let ctx = ClassifyContext {
            artifact_valid,
            parked_waiting: leg.parked_waiting,
            quota_probe: if quota_after.is_empty() {
                None
            } else {
                Some(quota_after.clone())
            },
        };
        let end_class = self
            .providers
            .get(&leg.provider)
            .ok_or_else(|| BenchError::InvalidJob(format!("missing provider '{}'", leg.provider)))?
            .adapter
            .classify(&leg.handle, &ctx)?;

        // Special case M1-T01e: `NO_ARTIFACT` gets EXACTLY ONE continuation asking for result.json!
        if end_class == EndClass::NoArtifact
            && !leg.continuation_attempted
            && leg.handle.session.is_some()
        {
            let resumed = self
                .providers
                .get(&leg.provider)
                .and_then(|reg| {
                    reg.adapter
                        .resume(
                            &leg.handle,
                            "Your session exited without a valid result.json. Write a valid result.json in the clone root and call ./ask done.",
                        )
                        .ok()
                });
            if let Some(resumed_handle) = resumed {
                let now_mono = self.host_clock.monotonic_now();
                leg.continuation_attempted = true;
                leg.handle = resumed_handle;
                leg.last_activity_at = now;
                leg.last_activity_mono = now_mono;
                leg.last_stream_bytes = 0;
                self.write_pid_record(&leg)?;
                self.active_legs.insert(leg.leg_id.clone(), leg);
                return Ok(());
            }
        }

        // Persist embargoed cards from validated `result.json` (`05-work-lifecycle.md` §7.1, M2-07).
        if let Some(ref res) = validated_result {
            if !res.cards.is_empty() {
                let embargo_target = leg
                    .pending_requests
                    .keys()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| leg.question_id.clone());
                let q_pool: Option<String> = self
                    .bench
                    .ledger()
                    .connection()
                    .query_row(
                        "SELECT pool FROM question WHERE id = ?1",
                        [&leg.question_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten();
                for card in &res.cards {
                    let cid = self.bench.ledger().next_id("c")?;
                    let pool = card.pool.clone().or_else(|| q_pool.clone());
                    let mut c_ev = json!({
                        "id": cid,
                        "kind": "card",
                        "statement": card.mechanism,
                        "origin": card.origin,
                        "evidence": res.evidence,
                        "base": leg.base_id,
                        "class": leg.question_class,
                        "leg": leg.leg_id,
                        "embargo": embargo_target,
                        "mechanism": card.mechanism,
                        "count": card.count,
                        "cheapest_test": card.cheapest_test,
                    });
                    if let Some(ref p) = pool {
                        c_ev["pool"] = json!(p);
                        c_ev["topics"] = json!([p]);
                    }
                    if let Some(ref st) = leg.sealed_to {
                        c_ev["sealed_to"] = json!(st);
                    }
                    self.bench
                        .ledger_mut()
                        .append("claim.added", "runner", c_ev)?;
                }
            }
        }

        // Compute tokens & record leg quota usage (early-leg cap & 3x-median jump alert).
        let tokens = parsed
            .last_usage()
            .map(|(t, _)| t.clone())
            .unwrap_or_default();
        if let (Some(b), Some(a)) = (
            leg.quota_before
                .iter()
                .find(|r| r.window == "week")
                .and_then(|r| r.used_fraction),
            quota_after
                .iter()
                .find(|r| r.window == "week")
                .and_then(|r| r.used_fraction),
        ) {
            let eval = self.pacer.record_leg_quota_usage(
                &leg.provider,
                &leg.question_kind,
                &leg.leg_id,
                "week",
                b,
                a,
                tokens.clone(),
                now,
            );
            if eval.over_early_cap {
                // Persist `held_kinds` in `provider.changed` so kind holds survive restarts!
                if let Some(ev) = self
                    .pacer
                    .provider(&leg.provider)
                    .map(enriched_provider_changed_event)
                {
                    self.bench
                        .ledger_mut()
                        .append("provider.changed", "runner", ev)?;
                }
                let out = self.alerts.emit(
                    AlertCode::LegOverCap,
                    Some(&leg.leg_id),
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::LegOverCap);
                }
            } else if eval.jump_alert {
                let out = self.alerts.emit(
                    AlertCode::QuotaJump,
                    Some(&leg.leg_id),
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::QuotaJump);
                }
            }
        }

        // Persist `leg.ended` event.
        let agent_secs = leg_elapsed_agent_secs_mono(&leg, self.host_clock.monotonic_now());
        let final_leg_state = if end_class == EndClass::Ok {
            "closed"
        } else {
            "lost"
        };
        let mut end_ev = json!({
            "id": leg.leg_id,
            "state": final_leg_state,
            "end_class": end_class.code(),
            "agent_seconds": agent_secs,
            "tokens": tokens,
            "stream": stream_hash,
            "raw": raw_hash,
        });
        if !quota_after.is_empty() {
            end_ev["quota_after"] = json!(quota_after);
        }
        if let Some(ref c) = leg.last_commit {
            end_ev["commit"] = json!(c);
        }
        if let Some(ref rh) = result_hash {
            end_ev["result"] = json!(rh);
        }
        self.bench
            .ledger_mut()
            .append("leg.ended", "runner", end_ev)?;
        self.remove_pid_record(&leg.leg_id);

        // Apply provider & failure-class transitions via `QuotaPacer` (M1-07).
        let probe_arg = if quota_after.is_empty() {
            None
        } else {
            Some(quota_after.as_slice())
        };
        let action = self
            .pacer
            .handle_end_class(&leg.provider, &end_class, probe_arg, now);

        if action.provider_event.is_some() {
            if let Some(prov_ev) = self
                .pacer
                .provider(&leg.provider)
                .map(enriched_provider_changed_event)
            {
                self.bench
                    .ledger_mut()
                    .append("provider.changed", "runner", prov_ev)?;
            }
        }

        // Emit alerts for provider/failure-class events (scoped by `record_id: Some(provider)`
        // for per-provider conditions so multiple providers don't collide or overwrite each other).
        match &end_class {
            EndClass::Quota(Some(_)) => {
                if self.pacer.earliest_wake_if_all_waiting().is_some() {
                    let out = self.alerts.emit(
                        AlertCode::ProvidersAllWaiting,
                        None,
                        now,
                        Some(self.bench.ledger_mut()),
                    )?;
                    if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                        report.emitted_alerts.push(AlertCode::ProvidersAllWaiting);
                    }
                }
            }
            EndClass::Quota(None) => {
                let streak = self
                    .pacer
                    .provider(&leg.provider)
                    .map(|rt| rt.unknown_quota_streak)
                    .unwrap_or(1);
                if streak >= 3 {
                    let out = self.alerts.emit(
                        AlertCode::LimitWithoutReset,
                        Some(&leg.provider),
                        now,
                        Some(self.bench.ledger_mut()),
                    )?;
                    if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                        report.emitted_alerts.push(AlertCode::LimitWithoutReset);
                    }
                } else if self.pacer.earliest_wake_if_all_waiting().is_some() {
                    let out = self.alerts.emit(
                        AlertCode::ProvidersAllWaiting,
                        None,
                        now,
                        Some(self.bench.ledger_mut()),
                    )?;
                    if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                        report.emitted_alerts.push(AlertCode::ProvidersAllWaiting);
                    }
                }
            }
            EndClass::Throttle => {
                let streak = self
                    .pacer
                    .provider(&leg.provider)
                    .map(|rt| rt.throttle_streak)
                    .unwrap_or(1);
                if streak >= 3 {
                    let out = self.alerts.emit(
                        AlertCode::ThrottlePersists,
                        Some(&leg.provider),
                        now,
                        Some(self.bench.ledger_mut()),
                    )?;
                    if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                        report.emitted_alerts.push(AlertCode::ThrottlePersists);
                    }
                }
            }
            EndClass::Auth => {
                let out = self.alerts.emit(
                    AlertCode::SignInLost,
                    Some(&leg.provider),
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::SignInLost);
                }
            }
            EndClass::Denied => {
                let out = self.alerts.emit(
                    AlertCode::ToolDenied,
                    Some(&leg.provider),
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::ToolDenied);
                }
            }
            EndClass::Refused => {
                let out = self.alerts.emit(
                    AlertCode::RefusedBySafeguards,
                    Some(&leg.question_id),
                    now,
                    Some(self.bench.ledger_mut()),
                )?;
                if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                    report.emitted_alerts.push(AlertCode::RefusedBySafeguards);
                }
            }
            _ => {}
        }

        // Update question state & failure counter (M1-06, Spec 05 §2.4, §2.5, §5.6).
        self.apply_question_transition_after_leg(
            &leg,
            &end_class,
            validated_result.as_ref(),
            now,
            report,
        )?;

        report.finalized_legs.push((leg.leg_id, end_class));
        Ok(())
    }

    fn apply_question_transition_after_leg(
        &mut self,
        leg: &ActiveLegRuntime,
        end_class: &EndClass,
        result: Option<&hx_core::LegResult>,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let qid = &leg.question_id;
        let current_failures: i64 = self
            .bench
            .ledger()
            .connection()
            .query_row("SELECT failures FROM question WHERE id = ?1", [qid], |r| {
                r.get(0)
            })
            .unwrap_or(0);

        let any_other_leg_on_q = self.active_legs.values().any(|l| l.question_id == *qid);
        let cur_q_state: Option<String> = self
            .bench
            .ledger()
            .connection()
            .query_row("SELECT state FROM question WHERE id = ?1", [qid], |r| {
                r.get(0)
            })
            .optional()
            .unwrap_or(None);

        // If a decisive verdict (or owner drop) already closed the question, NEVER reopen it
        // when a leg finishes cleanly during the grace period!
        if cur_q_state.as_deref() == Some("closed") {
            return Ok(());
        }

        // An issue about the judge waits for the owner's ruling, whoever else worked on the question.
        if judge_issue_of_blocked_question(self.bench.ledger(), qid)?.is_some() {
            return Ok(());
        }

        let reopen_if_alone = |ledger: &mut Ledger, qid: &str| -> Result<()> {
            if !any_other_leg_on_q {
                ledger.append(
                    "question.changed",
                    "runner",
                    json!({
                        "id": qid,
                        "state": "open",
                    }),
                )?;
            }
            Ok(())
        };

        match end_class {
            EndClass::Refused => {
                // M1-T01h: block immediately; never rephrase or resend!
                self.bench.ledger_mut().append(
                    "question.changed",
                    "runner",
                    json!({
                        "id": qid,
                        "state": "blocked",
                        "reason": "refused_by_safeguards",
                    }),
                )?;
            }
            EndClass::Context => {
                // M1-T01d: request compact (smaller) brief on successor; does NOT count as failure.
                self.compact_brief_questions.insert(qid.clone());
                reopen_if_alone(self.bench.ledger_mut(), qid)?;
            }
            EndClass::Quota(_) | EndClass::Throttle | EndClass::Auth | EndClass::Denied => {
                // Provider/adapter trouble: never increments question failure counter!
                reopen_if_alone(self.bench.ledger_mut(), qid)?;
            }
            EndClass::Hung => {
                // M1-T01f: one requeue without failing; subsequent hang counts as failure.
                if self.hung_requeued_questions.insert(qid.clone()) {
                    reopen_if_alone(self.bench.ledger_mut(), qid)?;
                } else {
                    self.record_question_failure(qid, current_failures + 1, "HUNG", now, report)?;
                }
            }
            EndClass::NoArtifact => {
                // After its one continuation failed (or couldn't resume): counts as failure.
                self.record_question_failure(
                    qid,
                    current_failures + 1,
                    "NO_ARTIFACT",
                    now,
                    report,
                )?;
            }
            EndClass::Error => {
                // M1-T01g: counts as question failure; stops after 2nd failure with alert!
                self.record_question_failure(qid, current_failures + 1, "ERROR", now, report)?;
            }
            EndClass::Ok => {
                if leg.handle.stopped_by_harness == Some(StopReason::Verdict) {
                    self.bench.ledger_mut().append(
                        "question.changed",
                        "runner",
                        json!({
                            "id": qid,
                            "state": "closed",
                            "answer": "decisive",
                            "reason": "verdict",
                        }),
                    )?;
                    let _ = lift_embargo_on_question_closed(self.bench.ledger_mut(), qid);
                } else if let Some(res) = result {
                    let issue = match res.issue.as_deref() {
                        Some(id) if res.answer == "blocked" => {
                            open_judge_issue(self.bench.ledger(), id.trim())?
                        }
                        _ => None,
                    };
                    if let Some(issue) = issue {
                        // The honest exit (05 §10.4): no failure is counted. The leg's end and its
                        // own result are already recorded.
                        self.bench.ledger_mut().append(
                            "question.changed",
                            "runner",
                            json!({
                                "id": qid,
                                "state": "blocked",
                                "reason": format!("{JUDGE_ISSUE_REASON}{issue}"),
                            }),
                        )?;
                    } else if res.answer == "blocked" {
                        self.record_question_failure(
                            qid,
                            current_failures + 1,
                            "answer_blocked",
                            now,
                            report,
                        )?;
                    } else if leg.question_kind == "account" && res.answer == "decisive" {
                        self.bench.ledger_mut().append(
                            "question.changed",
                            "runner",
                            json!({
                                "id": qid,
                                "state": "closed",
                                "answer": "decisive",
                                "reason": leg.leg_id,
                            }),
                        )?;
                        let _ = lift_embargo_on_question_closed(self.bench.ledger_mut(), qid);
                    } else {
                        // Partial / ceiling / build awaiting verdict -> back to open if no verdict closed it.
                        let cur_state: Option<String> = self
                            .bench
                            .ledger()
                            .connection()
                            .query_row("SELECT state FROM question WHERE id = ?1", [qid], |r| {
                                r.get(0)
                            })
                            .optional()
                            .unwrap_or(None);
                        if cur_state.as_deref() != Some("closed") {
                            reopen_if_alone(self.bench.ledger_mut(), qid)?;
                        }
                    }
                } else {
                    reopen_if_alone(self.bench.ledger_mut(), qid)?;
                }
            }
        }
        Ok(())
    }

    fn record_question_failure(
        &mut self,
        qid: &str,
        new_failures: i64,
        cause: &str,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        if new_failures >= 2 {
            // M1-T01g: stops after 2nd failure with alert; NO 3rd leg!
            self.bench.ledger_mut().append(
                "question.changed",
                "runner",
                json!({
                    "id": qid,
                    "state": "blocked",
                    "failures": new_failures,
                    "reason": format!("question_failed_twice ({cause})"),
                }),
            )?;
            let out = self.alerts.emit(
                AlertCode::QuestionFailedTwice,
                Some(qid),
                now,
                Some(self.bench.ledger_mut()),
            )?;
            if !matches!(out, crate::alerts::AlertDispatchOutcome::Deduplicated) {
                report.emitted_alerts.push(AlertCode::QuestionFailedTwice);
            }
        } else {
            self.bench.ledger_mut().append(
                "question.changed",
                "runner",
                json!({
                    "id": qid,
                    "state": "open",
                    "failures": new_failures,
                }),
            )?;
        }
        Ok(())
    }

    /// Picks the next open question(s) and dispatches cleared legs.
    ///
    /// - When `config.use_m2_scheduler` is enabled (automatic for multi-family supervisors):
    ///   uses the full 6-rule `Scheduler`, `VendorClearance`, `DispatchGate`, blind-pair shared
    ///   board snapshot, and cross-family takeover (M2-06 / M2-13).
    /// - Otherwise runs the single-provider M1 dispatch path.
    fn schedule_and_dispatch(&mut self, now: DateTime<Utc>, report: &mut TickReport) -> Result<()> {
        if self.providers.is_empty() {
            return Ok(());
        }
        if self.config.use_m2_scheduler {
            return self.schedule_and_dispatch_m2(now, report);
        }

        let lease_live = !self.host_faults.leases_suspended()
            && self.read_lease_expires_at()?.is_some_and(|e| e > now);
        let refused = if lease_live {
            self.record_goal_refusals(report)?
        } else {
            BTreeSet::new()
        };
        let Some((q_id, q_kind, q_class, rule_num)) = self.select_next_question(&refused)? else {
            return Ok(());
        };

        let provider = self.config.provider_name.clone();
        let stop_file_present = self.config.home_dir.join("STOP").exists();
        let paused_or_draining = self.is_paused_or_draining(&provider)?;
        let lease_expires_at = if self.host_faults.leases_suspended() {
            None
        } else {
            self.read_lease_expires_at()?
        };

        // Run adapter preflight (check 3).
        let preflight = self
            .providers
            .get(&provider)
            .ok_or_else(|| BenchError::InvalidJob(format!("missing provider '{provider}'")))?
            .adapter
            .preflight();
        if !preflight.ok {
            if let Some(reason) = preflight.reason {
                if handle_preflight_failure(
                    &provider,
                    reason,
                    now,
                    &mut self.pacer,
                    self.bench.ledger_mut(),
                    &mut self.alerts,
                )? {
                    if matches!(
                        reason,
                        PreflightRefusalReason::ApiKeyPresent
                            | PreflightRefusalReason::OverflowNotAttested
                            | PreflightRefusalReason::BareFlagForbidden
                    ) {
                        report.emitted_alerts.push(AlertCode::BillingGuard);
                    } else if reason == PreflightRefusalReason::VersionChanged {
                        report.emitted_alerts.push(AlertCode::ToolVersionChanged);
                    } else if reason == PreflightRefusalReason::NotSignedIn {
                        report.emitted_alerts.push(AlertCode::SignInLost);
                    }
                }
            }
        }

        // Ensure fresh quota sample if provider is Open & preflight ok & lease live.
        let prov_open = self
            .pacer
            .provider(&provider)
            .is_some_and(|rt| matches!(rt.state, ProviderState::Open));
        if !stop_file_present
            && !paused_or_draining
            && lease_expires_at.is_some_and(|e| e > now)
            && preflight.ok
            && prov_open
        {
            let expected_windows = self
                .providers
                .get(&provider)
                .map(|r| r.expected_windows.clone())
                .unwrap_or_default();
            let needs_probe = expected_windows.iter().any(|w| {
                self.pacer
                    .latest_sample(&provider, w)
                    .is_none_or(|s| !self.pacer.is_sample_fresh(&provider, s, now))
            });
            if needs_probe {
                let _ = self.probe_provider_quota_idle(&provider, now);
            }
        }

        let vendor_clearance = self.effective_vendor_clearance(&provider, preflight.clearance);
        let brief_clearance = match q_class.as_str() {
            "open" => Clearance::Open,
            "sealed" => Clearance::Sealed,
            _ => Clearance::Private,
        };

        if !self.check_and_record_start_gate(
            &provider,
            &q_id,
            &q_kind,
            brief_clearance,
            vendor_clearance,
            preflight,
            stop_file_present,
            paused_or_draining,
            lease_expires_at,
            now,
            report,
        )? {
            return Ok(());
        }

        let rule_val = json!(rule_num);
        self.spawn_leg_for_question(
            &provider,
            &q_id,
            &q_kind,
            &q_class,
            vendor_clearance,
            rule_val,
            (self.config.leg_ceiling_secs / 60).max(1) as u32,
            false,
            true,
            5,
            Vec::new(),
            None,
            None,
            now,
            report,
        )
    }

    /// Multi-family M2 scheduling & dispatch pass:
    /// - Evaluates every registered provider (`claude`, `codex`, `agy`) against preflight,
    ///   `VendorClearance`, `QuotaPacer` (pre-filtering `quota_unknown` / `over_pace` so healthy
    ///   families are never starved!), and host controls.
    /// - Wires D27 `evaluate_fleet_sizing` to shrink on >30m median wait and grow when idle.
    /// - Runs the 6-rule `Scheduler` (with D16/D17/D19, stale-price refusal, blind pairs, and
    ///   cross-family takeover preference on kill or `QUOTA`).
    /// - Captures a shared board snapshot so blind-pair briefs share an identical normalized hash.
    /// - Enforces `DispatchGate` and all 9 start checks before spawning each leg.
    fn schedule_and_dispatch_m2(
        &mut self,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let stop_file_present = self.config.home_dir.join("STOP").exists();
        if stop_file_present || self.disk_above_watermark {
            if stop_file_present {
                report.refused_reasons.push("stop_file".to_string());
            } else {
                report.refused_reasons.push("disk_low".to_string());
            }
            return Ok(());
        }

        let lease_expires_at = if self.host_faults.leases_suspended() {
            None
        } else {
            self.read_lease_expires_at()?
        };
        if !lease_expires_at.is_some_and(|e| e > now) {
            for p in &self.provider_order {
                if self.last_refusal.get(p).map(String::as_str) != Some("no_lease") {
                    self.bench.ledger_mut().append(
                        "start.refused",
                        "runner",
                        json!({"provider": p, "reason": "no_lease"}),
                    )?;
                    self.last_refusal.insert(p.clone(), "no_lease".to_string());
                }
            }
            report.refused_reasons.push("no_lease".to_string());
            return Ok(());
        }
        self.record_goal_refusals(report)?;

        // Preflight + quota freshness + pace pre-filtering + clearance check for every registered provider.
        let mut slots: Vec<ProviderSlot> = Vec::new();
        let mut preflights: BTreeMap<String, hx_adapters::PreflightOutcome> = BTreeMap::new();
        let mut clearances: BTreeMap<String, Clearance> = BTreeMap::new();

        let names = self.provider_order.clone();
        for pname in names {
            let paused_or_draining = self.is_paused_or_draining(&pname)?;
            let preflight = self.providers[&pname].adapter.preflight();
            if !preflight.ok {
                if let Some(reason) = preflight.reason {
                    if handle_preflight_failure(
                        &pname,
                        reason,
                        now,
                        &mut self.pacer,
                        self.bench.ledger_mut(),
                        &mut self.alerts,
                    )? {
                        if matches!(
                            reason,
                            PreflightRefusalReason::ApiKeyPresent
                                | PreflightRefusalReason::OverflowNotAttested
                                | PreflightRefusalReason::BareFlagForbidden
                        ) {
                            report.emitted_alerts.push(AlertCode::BillingGuard);
                        } else if reason == PreflightRefusalReason::VersionChanged {
                            report.emitted_alerts.push(AlertCode::ToolVersionChanged);
                        } else if reason == PreflightRefusalReason::NotSignedIn {
                            report.emitted_alerts.push(AlertCode::SignInLost);
                        }
                    }
                }
            }

            let prov_open = self
                .pacer
                .provider(&pname)
                .is_some_and(|rt| matches!(rt.state, ProviderState::Open));
            if !paused_or_draining
                && preflight.ok
                && prov_open
                && !self.provider_busy_for_probe(&pname)
            {
                let expected_windows = self.providers[&pname].expected_windows.clone();
                let needs_probe = expected_windows.iter().any(|w| {
                    self.pacer
                        .latest_sample(&pname, w)
                        .is_none_or(|s| !self.pacer.is_sample_fresh(&pname, s, now))
                });
                if needs_probe {
                    let _ = self.probe_provider_quota_idle(&pname, now);
                }
            }

            // Pre-filter `quota_unknown` and `over_pace` providers BEFORE running the scheduler
            // so unavailable providers do NOT claim slots and starve healthy families!
            let mut pace_ok = prov_open;
            if !paused_or_draining && preflight.ok && prov_open {
                let prev_state = self.pacer.provider(&pname).map(|rt| rt.state.clone());
                if let Err(refusal) = self.pacer.check_pace(&pname, now) {
                    pace_ok = false;
                    let new_state = self.pacer.provider(&pname).map(|rt| rt.state.clone());
                    if new_state != prev_state {
                        if let Some(ev) = self
                            .pacer
                            .provider(&pname)
                            .map(enriched_provider_changed_event)
                        {
                            self.bench
                                .ledger_mut()
                                .append("provider.changed", "runner", ev)?;
                        }
                    }
                    let reason_code = refusal.reason_code();
                    if self.last_refusal.get(&pname).map(String::as_str)
                        != Some(reason_code.as_str())
                    {
                        self.bench.ledger_mut().append(
                            "start.refused",
                            "runner",
                            json!({
                                "provider": pname,
                                "reason": reason_code,
                            }),
                        )?;
                        self.last_refusal.insert(pname.clone(), reason_code.clone());
                    }
                    report.refused_reasons.push(reason_code);
                }
            }

            let vendor_cl = self.effective_vendor_clearance(&pname, preflight.clearance);
            let active_sessions = self
                .active_legs
                .values()
                .filter(|l| l.provider == pname && l.state != LegStateKind::Waiting)
                .count();
            let session_limit = self
                .pacer
                .provider(&pname)
                .map(|rt| rt.session_limit as usize)
                .unwrap_or(self.providers[&pname].session_ceiling as usize);
            let available = !paused_or_draining && preflight.ok && prov_open && pace_ok;

            let reg = &self.providers[&pname];
            slots.push(ProviderSlot {
                provider: reg.provider,
                family: reg.family.clone(),
                clearance: vendor_cl,
                active_sessions,
                session_limit,
                available,
                quota_on_pace: available,
            });
            preflights.insert(pname.clone(), preflight);
            clearances.insert(pname, vendor_cl);
        }

        if !slots.iter().any(|s| s.free_sessions() > 0) {
            return Ok(());
        }

        // Wire D27 dynamic fleet sizing (`evaluate_fleet_sizing`, bounded by `config.fleet_ceiling`).
        let hard_fleet_ceiling = (self.config.fleet_ceiling as usize).max(1);
        let queued_or_ready_jobs = self
            .bench
            .state()
            .jobs
            .values()
            .filter(|j| matches!(j.state, JobState::Queued | JobState::Ready))
            .count();
        let waiting_priced_questions: usize = self
            .bench
            .ledger()
            .connection()
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM question q JOIN claim c ON q.price = c.id \
                     WHERE q.kind = 'build' AND q.state = 'open' \
                       AND c.kind = 'price' AND c.origin = 'measured' \
                       AND NOT {PRICE_IS_STALE} AND c.withdrawn = 0 \
                       AND NOT EXISTS (SELECT 1 FROM leg l WHERE l.question = q.id AND l.state IN ('starting','running','waiting'))"
                ),
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
        let recent_job_waits_s: Vec<f64> = {
            let mut stmt = self
                .bench
                .ledger()
                .connection()
                .prepare(
                    "SELECT wait_s FROM job WHERE wait_s IS NOT NULL \
                     ORDER BY created_at DESC, id DESC LIMIT 10",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let mut vals: Vec<f64> = stmt
                .query_map([], |r| r.get::<_, f64>(0))
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
                .filter_map(std::result::Result::ok)
                .collect();
            vals.reverse();
            vals
        };
        let available_families = slots
            .iter()
            .filter(|s| s.available)
            .map(|s| s.family.as_str())
            .collect::<BTreeSet<_>>()
            .len();
        let any_spare = slots
            .iter()
            .any(|s| s.quota_on_pace && s.free_sessions() > 0);
        let sizing_input = FleetSizingInput {
            current_target_legs: self.target_fleet_legs.min(hard_fleet_ceiling).max(1),
            queued_or_ready_jobs,
            waiting_priced_questions,
            any_provider_quota_on_pace_with_spare_session: any_spare,
            recent_job_waits_s,
            available_families,
        };
        self.target_fleet_legs = match self.scheduler.evaluate_fleet_sizing(&sizing_input) {
            FleetSizingDecision::AddLeg {
                new_target_legs, ..
            }
            | FleetSizingDecision::RemoveLeg {
                new_target_legs, ..
            } => new_target_legs.clamp(1, hard_fleet_ceiling),
            FleetSizingDecision::Hold { target_legs, .. } => {
                target_legs.clamp(1, hard_fleet_ceiling)
            }
        };

        let active_fleet_legs = self
            .active_legs
            .values()
            .filter(|l| l.state != LegStateKind::Waiting)
            .count();
        let fleet_size = self.target_fleet_legs;
        if active_fleet_legs >= fleet_size {
            return Ok(());
        }

        let active_card_lanes = self
            .active_legs
            .values()
            .filter(|l| l.state != LegStateKind::Waiting && l.can_request_card)
            .count();
        let d17_occupied = self
            .d17_leg_id
            .as_ref()
            .is_some_and(|id| self.active_legs.contains_key(id));

        let pass_input = SchedulePassInput {
            providers: slots.clone(),
            fleet_size,
            free_slots: fleet_size.saturating_sub(active_fleet_legs),
            active_card_lanes,
            d17_lane_occupied: d17_occupied,
            conflicting_piece_pairs: self.conflicting_piece_pairs.clone(),
        };

        let pass_out = self
            .scheduler
            .schedule_pass(self.bench.ledger_mut(), &pass_input)?;

        for stale in &pass_out.stale_price_refusals {
            report
                .refused_reasons
                .push(format!("stale_price:{}", stale.question_id));
        }

        if pass_out.assignments.is_empty() {
            return Ok(());
        }

        // Capture ONE shared board snapshot for this pass so blind pairs receive identical briefs
        // apart from `{leg}` id (`05-work-lifecycle.md` §7.1 & §8.1 rule 6, M2-07).
        let shared_board = capture_raw_board_snapshot(self.bench.ledger())?;

        // Ensure all legs dispatched onto the SAME question in this pass (blind pairs) share
        // the same `is_d17_largest_pool` brief flag so their normalized brief hashes match (D26).
        let mut q_d17_flag: BTreeMap<String, bool> = BTreeMap::new();
        for a in &pass_out.assignments {
            if a.is_d17_largest_pool {
                q_d17_flag.insert(a.question_id.clone(), true);
            }
        }

        // Track providers already assigned during this pass so cross-family takeover swaps stay
        // within session ceilings.
        let mut extra_assigned_sessions: BTreeMap<String, usize> = BTreeMap::new();
        let mut assigned_families_per_q: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for mut assign in pass_out.assignments {
            if let Some(&shared_d17) = q_d17_flag.get(&assign.question_id) {
                assign.is_d17_largest_pool = shared_d17;
            }
            let q_sealed = query_question_sealed_to(self.bench.ledger(), &assign.question_id)?;

            // If assigned provider holds this kind (`cap_hold`), swap to another healthy cleared
            // provider before checking the gate so healthy families are never starved!
            let held_on_assigned = self
                .pacer
                .provider(assign.provider.as_str())
                .is_some_and(|rt| rt.held_kinds.contains(&assign.kind));
            if held_on_assigned {
                let active_fams = self.active_families_for_question(&assign.question_id);
                let alt_slot = slots.iter().find(|s| {
                    let pname = s.provider.as_str();
                    let used = s.active_sessions
                        + extra_assigned_sessions.get(pname).copied().unwrap_or(0);
                    let not_held = self
                        .pacer
                        .provider(pname)
                        .is_none_or(|rt| !rt.held_kinds.contains(&assign.kind));
                    pname != assign.provider.as_str()
                        && s.available
                        && not_held
                        && used < s.session_limit
                        && s.allows_class(assign.class, q_sealed.as_deref())
                        && !active_fams.contains(&s.family)
                        && !assigned_families_per_q
                            .get(&assign.question_id)
                            .is_some_and(|fs| fs.contains(&s.family))
                });
                if let Some(alt) = alt_slot {
                    assign.provider = alt.provider;
                    assign.family = alt.family.clone();
                }
            }

            // Cross-family takeover preference (M2-06 / M2-T02):
            // If this question's most recent ended leg failed (`lost`) on `assign.provider`,
            // prefer another cleared available provider/family so takeover crosses families!
            if let Some((_, _, _, Some(last_lost_provider))) =
                query_latest_ended_leg_with_provider(self.bench.ledger(), &assign.question_id)?
            {
                if last_lost_provider == assign.provider.as_str() {
                    let active_fams = self.active_families_for_question(&assign.question_id);
                    let alt_slot = slots.iter().find(|s| {
                        let pname = s.provider.as_str();
                        let used = s.active_sessions
                            + extra_assigned_sessions.get(pname).copied().unwrap_or(0);
                        let not_held = self
                            .pacer
                            .provider(pname)
                            .is_none_or(|rt| !rt.held_kinds.contains(&assign.kind));
                        pname != last_lost_provider
                            && s.available
                            && not_held
                            && used < s.session_limit
                            && s.allows_class(assign.class, q_sealed.as_deref())
                            && !active_fams.contains(&s.family)
                            && !assigned_families_per_q
                                .get(&assign.question_id)
                                .is_some_and(|fs| fs.contains(&s.family))
                    });
                    if let Some(alt) = alt_slot {
                        assign.provider = alt.provider;
                        assign.family = alt.family.clone();
                    }
                }
            }

            let pname = assign.provider.as_str().to_string();
            let Some(preflight) = preflights.get(&pname).cloned() else {
                continue;
            };
            let vendor_cl = clearances.get(&pname).copied().unwrap_or(Clearance::Open);
            let brief_cl = privacy_to_clearance(assign.class);
            let paused_or_draining = self.is_paused_or_draining(&pname)?;

            if !self.check_and_record_start_gate(
                &pname,
                &assign.question_id,
                &assign.kind,
                brief_cl,
                vendor_cl,
                preflight,
                stop_file_present,
                paused_or_draining,
                lease_expires_at,
                now,
                report,
            )? {
                continue;
            }

            *extra_assigned_sessions.entry(pname.clone()).or_insert(0) += 1;
            assigned_families_per_q
                .entry(assign.question_id.clone())
                .or_default()
                .insert(assign.family.clone());

            self.spawn_leg_for_assignment(&assign, vendor_cl, Some(&shared_board), now, report)?;
        }

        Ok(())
    }

    fn active_families_for_question(&self, question_id: &str) -> BTreeSet<String> {
        self.active_legs
            .values()
            .filter(|l| l.question_id == question_id)
            .map(|l| l.family.clone())
            .collect()
    }

    /// The questions whose goal lets no leg start (11 §13.4). They take no slot and hold up no other
    /// goal. Each reason is written once, and again only when it changes.
    fn record_goal_refusals(&mut self, report: &mut TickReport) -> Result<BTreeSet<String>> {
        if !self.config.require_charter {
            return Ok(BTreeSet::new());
        }
        let refused = questions_refused_by_goal(self.bench.ledger())?;
        for (question, why) in &refused {
            let (reason, detail) = why.split_once(": ").unwrap_or((why, ""));
            report.refused_reasons.push(reason.to_string());
            if self.goal_refusals.get(question) == Some(why) {
                continue;
            }
            self.bench.ledger_mut().append(
                "start.refused",
                "runner",
                json!({
                    "provider": self.provider_order.first(),
                    "question": question,
                    "reason": reason,
                    "detail": detail,
                }),
            )?;
        }
        let ids = refused.keys().cloned().collect();
        self.goal_refusals = refused;
        Ok(ids)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_and_record_start_gate(
        &mut self,
        provider: &str,
        q_id: &str,
        q_kind: &str,
        brief_clearance: Clearance,
        vendor_clearance: Clearance,
        preflight: hx_adapters::PreflightOutcome,
        stop_file_present: bool,
        paused_or_draining: bool,
        lease_expires_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<bool> {
        let active_provider_sessions = self
            .active_legs
            .values()
            .filter(|l| l.provider == provider && l.state != LegStateKind::Waiting)
            .count() as u32;
        let active_fleet_legs = self
            .active_legs
            .values()
            .filter(|l| l.state != LegStateKind::Waiting)
            .count() as u32;

        let check_input = StartCheckInput {
            provider: provider.to_string(),
            kind: q_kind.to_string(),
            stop_file_present,
            paused_or_draining,
            lease_expires_at,
            preflight,
            brief_class: brief_clearance,
            vendor_clearance,
            active_provider_sessions_with_subagents: active_provider_sessions,
            active_fleet_legs,
            fleet_ceiling: self.config.fleet_ceiling,
            disk_above_watermark: self.disk_above_watermark,
        };

        let prev_prov_state = self.pacer.provider(provider).map(|rt| rt.state.clone());

        if let Err(refusal) = self.pacer.check_can_start(&check_input, now) {
            let reason_code = refusal.reason_code();

            // Persist `provider.changed` if check_pace transitioned provider to Paced.
            let new_prov_state = self.pacer.provider(provider).map(|rt| rt.state.clone());
            if new_prov_state != prev_prov_state {
                if let Some(ev) = self
                    .pacer
                    .provider(provider)
                    .map(enriched_provider_changed_event)
                {
                    self.bench
                        .ledger_mut()
                        .append("provider.changed", "runner", ev)?;
                }
            }

            // Deduplicated `start.refused` event (07-quota.md §8).
            if self.last_refusal.get(provider).map(String::as_str) != Some(reason_code.as_str()) {
                self.bench.ledger_mut().append(
                    "start.refused",
                    "runner",
                    json!({
                        "provider": provider,
                        "question": q_id,
                        "reason": reason_code,
                    }),
                )?;
                self.last_refusal
                    .insert(provider.to_string(), reason_code.clone());
            }
            report.refused_reasons.push(reason_code);
            return Ok(false);
        }

        self.last_refusal.remove(provider);
        Ok(true)
    }

    fn spawn_leg_for_assignment(
        &mut self,
        assign: &ScheduledAssignment,
        vendor_clearance: Clearance,
        board_snapshot: Option<&[BoardEntry]>,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let provider = assign.provider.as_str().to_string();
        let ceiling_mins = if assign.kind == "lift" {
            assign.ceiling_minutes
        } else {
            ((self.config.leg_ceiling_secs / 60).max(1) as u32).min(assign.ceiling_minutes.max(1))
        };
        self.spawn_leg_for_question(
            &provider,
            &assign.question_id,
            &assign.kind,
            assign.class.as_str(),
            vendor_clearance,
            assign.rule.as_ledger_value(),
            ceiling_mins,
            assign.is_d17_largest_pool,
            assign.can_request_card,
            assign.card_priority,
            assign.forbidden_forms.clone(),
            assign.target_override,
            board_snapshot,
            now,
            report,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_leg_for_question(
        &mut self,
        provider: &str,
        q_id: &str,
        q_kind: &str,
        q_class: &str,
        vendor_clearance: Clearance,
        rule_val: Value,
        ceiling_minutes: u32,
        is_d17_lane: bool,
        can_request_card: bool,
        card_priority: u8,
        forbidden_forms: Vec<String>,
        target_override: Option<f64>,
        board_snapshot: Option<&[BoardEntry]>,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<()> {
        let (family_name, model_name, expected_windows) = {
            let reg = self
                .providers
                .get(provider)
                .ok_or_else(|| BenchError::InvalidJob(format!("missing provider '{provider}'")))?;
            (
                reg.family.clone(),
                reg.model_name.clone(),
                reg.expected_windows.clone(),
            )
        };

        let leg_id = self.bench.ledger().next_id("l")?;
        let sealed_to = query_question_sealed_to(self.bench.ledger(), q_id)?;

        // Resolve base commit:
        // - For `lift` (or `open` questions when a public base exists), use the question's base or
        //   latest `open` base so an `open`-only leg NEVER checks out a `private` champion tree!
        // - Otherwise use the question's base or latest base.
        let (base_id, base_commit) =
            resolve_base_for_question(self.bench.ledger(), q_id, q_kind, q_class)?;

        // Check if this is a successor leg (D7 relay handoff).
        let prev_leg = query_latest_ended_leg(self.bench.ledger(), q_id)?;
        let use_compact = self.compact_brief_questions.remove(q_id);
        let brief_mode = if use_compact {
            BriefMode::Compact { max_fact_lines: 4 }
        } else {
            BriefMode::Standard
        };

        // Effective clearance for brief compilation: per Spec 08 §3, a vendor cleared for Private
        // may also see records sealed to its own family; Open-only sees only Open.
        let gate_clearance = if vendor_clearance >= Clearance::Private
            && sealed_to.as_deref() == Some(family_name.as_str())
        {
            PrivacyClass::Sealed
        } else {
            clearance_to_privacy(vendor_clearance)
        };

        let mut breq = BriefRequest::new(&leg_id, q_id, &family_name, gate_clearance);
        breq.ceiling_minutes = ceiling_minutes.max(1);
        breq.unit = self
            .bench
            .pack()
            .pack
            .unit
            .clone()
            .unwrap_or_else(|| "units".to_string());
        breq.editable = self.bench.pack().editable.clone();
        breq.mode = brief_mode;
        breq.largest_pool_lane = is_d17_lane || target_override.is_some();
        if let Some(board) = board_snapshot {
            breq.board_snapshot = Some(board.to_vec());
        }
        if let Some(reopen) =
            reopen_context_for_question(self.bench.ledger(), q_id).map_err(BenchError::Core)?
        {
            breq.reopen = Some(reopen);
        }
        if let Some((ref prev_id, ref prev_class, _)) = prev_leg {
            breq.handoff = Some(HandoffContext {
                previous_leg: prev_id.clone(),
                end_class: prev_class.clone(),
                diff_file: "inbox/previous.diff".to_string(),
                unfinished: None,
            });
        }

        let mut compiled = match compile_brief(self.bench.ledger(), &breq) {
            Ok(compiled) => compiled,
            Err(refusal) => return self.refuse_brief(q_id, refusal, report),
        };

        // Thread D16 `forbidden_forms` (ChangeDesign) and D27 `can_request_card == false` into
        // the brief while preserving `DispatchGate` citation safety.
        if !forbidden_forms.is_empty() {
            let mut addendum = String::from(
                "\n## Design change constraint (D16)\nAvoid repeating previously tried forms:\n",
            );
            for form in &forbidden_forms {
                // Keep only single-line form descriptions from ledger closures/legs.
                let clean = form.replace(['\r', '\n'], " ");
                addendum.push_str("- ");
                addendum.push_str(clean.trim());
                addendum.push('\n');
            }
            let candidate_text = format!("{}{}", compiled.text, addendum);
            let gate = DispatchGate::for_leg(gate_clearance, &family_name, &leg_id, q_id);
            if gate
                .check_brief(
                    self.bench.ledger(),
                    &compiled.for_gate(&candidate_text),
                    compiled.class,
                    &[q_id.to_string()],
                )
                .is_ok()
            {
                compiled.text = candidate_text;
            }
        }
        if !can_request_card {
            compiled
                .text
                .push_str("\nIn this lane you have no requests for a measurement, whatever is said above. Use ./ask check, then hand in.\n");
        }

        // Final explicit DispatchGate verification before creating clone or spawning adapter (M2-05).
        let gate = DispatchGate::for_leg(gate_clearance, &family_name, &leg_id, q_id);
        if let Err(refusal) = gate.check_brief(
            self.bench.ledger(),
            &compiled.for_gate(&compiled.text),
            compiled.class,
            &[q_id.to_string()],
        ) {
            return self.refuse_brief(q_id, refusal, report);
        }

        let brief_hash = self.bench.ledger().store_blob(compiled.text.as_bytes())?;

        // Provision clean local clone without remotes (D5, M1-02).
        let clone = create_leg_clone(
            &self.zone,
            &leg_id,
            &base_commit,
            self.config.ask_binary.as_deref(),
            Some(&compiled.text),
        )?;

        // Copy pack contract into `inbox/contract.md`.
        let contract_src = self.config.pack_dir.join(&self.bench.pack().pack.contract);
        if contract_src.is_file() {
            let bytes = fs::read(&contract_src)?;
            let _ = write_inbox_file(&clone.inbox_dir, "contract.md", &bytes);
        }

        // Write `inbox/previous.diff` for successor legs (D7, M2-06 / M2-T02).
        // Contains ONLY git diff against base, NEVER any line of the previous leg's transcript!
        if let Some((_, _, ref prev_commit_opt)) = prev_leg {
            let diff_bytes = match prev_commit_opt {
                Some(pc) if pc != &base_commit => {
                    git_diff_commits(&self.config.repo_dir, &base_commit, pc).unwrap_or_default()
                }
                _ => b"# no file changes in previous leg\n".to_vec(),
            };
            let _ = write_inbox_file(&clone.inbox_dir, "previous.diff", &diff_bytes);
        }

        // Capture quota_before from pacer's latest samples.
        let quota_before: Vec<QuotaProbeRow> = expected_windows
            .iter()
            .filter_map(|w| self.pacer.latest_sample(provider, w))
            .map(|s| QuotaProbeRow {
                provider: s.provider.clone(),
                window: s.window.clone(),
                used_fraction: s.used,
                resets_at: s.resets_at,
                window_duration_secs: None,
                source: s.source.clone(),
                observed_at: s.observed_at,
            })
            .collect();

        // Spawn tool via the assigned provider's adapter.
        let raw_dir = self.config.home_dir.join("legs").join(&leg_id);
        fs::create_dir_all(&raw_dir)?;
        fs::write(raw_dir.join("brief.md"), compiled.text.as_bytes())?;

        let start_spec = LegStartSpec {
            leg: leg_id.clone(),
            question: q_id.to_string(),
            tool: provider.to_string(),
            model: model_name.clone(),
            clone: clone.clone_dir.clone(),
            brief: clone.brief_path.clone(),
            raw_dir: raw_dir.clone(),
            ceilings: LegCeilings {
                agent_seconds: (ceiling_minutes as u64) * 60,
                input_tokens: None,
                quota_points: Some(self.config.pacer_config.early_leg_cap_points),
            },
            pack_env: BTreeMap::new(),
        };

        let handle = self
            .providers
            .get(provider)
            .ok_or_else(|| BenchError::InvalidJob(format!("missing provider '{provider}'")))?
            .adapter
            .start(&start_spec)?;
        let tool_version = handle.tool_version.clone();
        let now_mono = self.host_clock.monotonic_now();

        let runtime = ActiveLegRuntime {
            leg_id: leg_id.clone(),
            question_id: q_id.to_string(),
            question_kind: q_kind.to_string(),
            question_class: q_class.to_string(),
            provider: provider.to_string(),
            family: family_name.clone(),
            vendor_clearance,
            sealed_to,
            is_d17_lane,
            can_request_card,
            card_priority,
            forbidden_forms: forbidden_forms.clone(),
            target_override,
            base_id: base_id.clone(),
            base_commit: base_commit.clone(),
            clone_dir: clone.clone_dir,
            brief_text: compiled.text,
            brief_hash: brief_hash.clone(),
            handle,
            state: LegStateKind::Running,
            started_at: now,
            accumulated_agent_secs: 0.0,
            running_since: Some(now),
            running_since_mono: Some(now_mono),
            last_activity_at: now,
            last_activity_mono: now_mono,
            last_stream_bytes: 0,
            last_auto_snapshot_at: now,
            quota_before: quota_before.clone(),
            continuation_attempted: false,
            parked_waiting: false,
            waiting_for_jobs: Vec::new(),
            done_accepted: false,
            last_commit: None,
            verdict_decisive_at: None,
            pending_requests: BTreeMap::new(),
        };

        // Write `pid.json` BEFORE appending `leg.started` so a crash immediately after spawn
        // still leaves PID/PGID metadata for `reconcile_previous_legs`!
        self.write_pid_record(&runtime)?;

        // Record `leg.started` and `question.changed(active)` in Ledger.
        let mut start_ev = json!({
            "id": leg_id,
            "question": q_id,
            "family": family_name,
            "provider": provider,
            "model": model_name,
            "tool_version": tool_version,
            "base": base_id,
            "commit": base_commit,
            "brief": brief_hash,
            "rule": rule_val,
            "ceiling_minutes": ceiling_minutes,
            "can_request_card": can_request_card,
            "card_priority": card_priority,
            "state": "running",
        });
        if let Some(t) = target_override {
            start_ev["target_override"] = json!(t);
        }
        if !forbidden_forms.is_empty() {
            start_ev["forbidden_forms"] = json!(forbidden_forms);
        }
        if let Some((ref prev_id, _, _)) = prev_leg {
            start_ev["succeeds"] = json!(prev_id);
        }
        if !quota_before.is_empty() {
            start_ev["quota_before"] = json!(quota_before);
        }
        self.bench
            .ledger_mut()
            .append("leg.started", "runner", start_ev)?;
        self.bench.ledger_mut().append(
            "question.changed",
            "runner",
            json!({
                "id": q_id,
                "state": "active",
            }),
        )?;

        if is_d17_lane {
            self.d17_leg_id = Some(leg_id.clone());
        }

        self.active_legs.insert(leg_id.clone(), runtime);
        report.dispatched_legs.push(leg_id);
        Ok(())
    }

    /// A brief that is refused blocks its own question and no other. One that rests on a stale price
    /// waits for the new price.
    fn refuse_brief(
        &mut self,
        q_id: &str,
        refusal: hx_core::HxCoreError,
        report: &mut TickReport,
    ) -> Result<()> {
        let why = match refusal {
            hx_core::HxCoreError::Epistemic(why) => why,
            hx_core::HxCoreError::NotFound(what) => format!("{what} is not in the ledger"),
            other => return Err(BenchError::Core(other)),
        };
        report.refused_reasons.push(format!("brief_refused:{q_id}"));
        if why.starts_with("stale_price") {
            return Ok(());
        }
        self.bench.ledger_mut().append(
            "question.changed",
            "runner",
            json!({"id": q_id, "state": "blocked", "reason": format!("brief_refused: {why}")}),
        )?;
        Ok(())
    }

    /// Picks the next schedulable `open` question according to `05-work-lifecycle.md` §3.1-3.2:
    /// 1. Owner-pinned questions first (skipping stale-price builds).
    /// 2. Priced `build` questions ranked by `measured_ceiling * capture_ratio / expected_card_mins`.
    /// 3. `account` questions (rule 6).
    /// 4. Unpriced `build` / other open questions.
    ///
    /// `refused` are the questions that the start gate of their goal refuses.
    fn select_next_question(
        &self,
        refused: &BTreeSet<String>,
    ) -> Result<Option<(String, String, String, u32)>> {
        let mut stmt = self
            .bench
            .ledger()
            .connection()
            .prepare(&format!(
                "SELECT q.id, q.kind, q.class, q.pinned, q.price, \
                        c.value, {PRICE_IS_STALE}, c.origin \
                 FROM question q \
                 LEFT JOIN claim c ON c.id = q.price \
                 WHERE q.state = 'open' \
                 ORDER BY q.pinned DESC, q.created_at ASC, q.id ASC",
            ))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        struct Cand {
            id: String,
            kind: String,
            class: String,
            pinned: bool,
            has_price: bool,
            price_val: f64,
            price_stale: bool,
            price_measured: bool,
        }

        let mut cands = Vec::new();
        let rows = stmt
            .query_map([], |r| {
                Ok(Cand {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    class: r.get(2)?,
                    pinned: r.get::<_, i64>(3)? != 0,
                    has_price: r.get::<_, Option<String>>(4)?.is_some(),
                    price_val: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
                    price_stale: r.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0,
                    price_measured: r.get::<_, Option<String>>(7)?.as_deref() == Some("measured"),
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for r in rows {
            let c = r.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            // D11: never dispatch a build citing a stale price.
            if c.kind == "build" && c.has_price && c.price_stale {
                continue;
            }
            if refused.contains(&c.id) {
                continue;
            }
            cands.push(c);
        }

        // 1. Pinned questions first.
        if let Some(p) = cands.iter().find(|c| c.pinned) {
            return Ok(Some((p.id.clone(), p.kind.clone(), p.class.clone(), 0)));
        }
        // 2. Priced build questions ranked by measured ceiling (rule 5).
        let best_priced = cands
            .iter()
            .filter(|c| c.kind == "build" && c.has_price && c.price_measured && !c.price_stale)
            .max_by(|a, b| a.price_val.total_cmp(&b.price_val));
        if let Some(p) = best_priced {
            return Ok(Some((p.id.clone(), p.kind.clone(), p.class.clone(), 5)));
        }
        // 3. Account questions (rule 6).
        if let Some(a) = cands.iter().find(|c| c.kind == "account") {
            return Ok(Some((a.id.clone(), a.kind.clone(), a.class.clone(), 6)));
        }
        // 4. Unpriced build / other open questions.
        if let Some(u) = cands.first() {
            return Ok(Some((u.id.clone(), u.kind.clone(), u.class.clone(), 5)));
        }
        Ok(None)
    }

    fn read_lease_expires_at(&self) -> Result<Option<DateTime<Utc>>> {
        let Some(val) = self.bench.ledger().get_state("lease")? else {
            return Ok(None);
        };
        if !val.get("active").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(None);
        }
        let Some(s) = val.get("until").and_then(Value::as_str) else {
            return Ok(None);
        };
        Ok(DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|d| d.with_timezone(&Utc)))
    }

    fn is_paused_or_draining(&self, provider: &str) -> Result<bool> {
        for key in ["pause", "drain", &format!("pause:{provider}")] {
            if let Some(val) = self.bench.ledger().get_state(key)? {
                if val.get("active").and_then(Value::as_bool).unwrap_or(false) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn write_pid_record(&self, leg: &ActiveLegRuntime) -> Result<()> {
        let dir = self.config.home_dir.join("legs").join(&leg.leg_id);
        fs::create_dir_all(&dir)?;
        let rec = LegPidRecord {
            leg_id: leg.leg_id.clone(),
            question_id: leg.question_id.clone(),
            pid: leg.handle.pid,
            pgid: leg.handle.pgid,
            clone_dir: leg.clone_dir.clone(),
            base_commit: leg.base_commit.clone(),
        };
        atomic_write_json(&dir.join("pid.json"), &rec)?;
        Ok(())
    }

    fn remove_pid_record(&self, leg_id: &str) {
        let path = self
            .config
            .home_dir
            .join("legs")
            .join(leg_id)
            .join("pid.json");
        let _ = fs::remove_file(path);
    }
}

// ---------------------------------------------------------------------------
// Internal Startup & Utility Helpers
// ---------------------------------------------------------------------------

fn leg_elapsed_agent_secs_mono(leg: &ActiveLegRuntime, now_mono: StdDuration) -> f64 {
    match leg.running_since_mono {
        Some(since_mono) => {
            leg.accumulated_agent_secs + now_mono.saturating_sub(since_mono).as_secs_f64()
        }
        None => leg.accumulated_agent_secs,
    }
}

/// Builds a `provider.changed` event carrying full restart-critical fields (`until`, `reason`,
/// `session_limit`, `held_kinds`, streaks, and throttle/recovery timestamps).
fn enriched_provider_changed_event(rt: &ProviderRuntime) -> Value {
    let mut ev = rt.to_provider_changed_event();
    if let Some(obj) = ev.as_object_mut() {
        obj.insert(
            "held_kinds".to_string(),
            json!(rt.held_kinds.iter().cloned().collect::<Vec<_>>()),
        );
        obj.insert("throttle_streak".to_string(), json!(rt.throttle_streak));
        obj.insert(
            "unknown_quota_streak".to_string(),
            json!(rt.unknown_quota_streak),
        );
        if let Some(ts) = rt.last_throttle_at {
            obj.insert("last_throttle_at".to_string(), json!(ts.to_rfc3339()));
        }
        if let Some(ts) = rt.last_session_recovery_at {
            obj.insert(
                "last_session_recovery_at".to_string(),
                json!(ts.to_rfc3339()),
            );
        }
    }
    ev
}

/// Hydrate parked (`state = 'waiting'`) legs from SQLite on supervisor startup so parked legs
/// and their pending questions/requests survive restarts without being orphaned.
fn hydrate_waiting_legs_from_ledger(
    work_legs_dir: &Path,
    ledger: &Ledger,
    now: DateTime<Utc>,
    now_mono: StdDuration,
) -> Result<BTreeMap<String, ActiveLegRuntime>> {
    type WaitingRow = (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        f64,
        Option<String>,
        Option<String>,
        String,
        String,
        Option<String>,
        String,
    );
    let rows: Vec<WaitingRow> = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT l.id, l.question, l.family, l.provider, l.base, l.base_commit, \
                        l.brief_hash, l.started_at, COALESCE(l.agent_seconds, 0.0), \
                        l.commit_hash, l.session, q.kind, q.class, q.sealed_to, l.tool_version \
                 FROM leg l JOIN question q ON l.question = q.id \
                 WHERE l.state = 'waiting' ORDER BY l.started_at ASC, l.id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let mapped = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        mapped
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
    };

    let mut out = BTreeMap::new();
    for (
        leg_id,
        question_id,
        family,
        provider,
        base_id,
        base_commit,
        brief_hash,
        started_str,
        agent_secs,
        last_commit,
        session,
        q_kind,
        q_class,
        sealed_to,
        tool_version,
    ) in rows
    {
        let started_at = DateTime::parse_from_rfc3339(&started_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(now);
        let clone_dir = work_legs_dir.join(&leg_id);
        let brief_text = if !brief_hash.is_empty() {
            ledger
                .read_blob(&brief_hash)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let vendor_clearance = match q_class.as_str() {
            "open" => Clearance::Open,
            "sealed" => Clearance::Sealed,
            _ => Clearance::Private,
        };

        // Reconstruct `pending_requests` (`series_id -> request_id`) from `series` table.
        let mut pending_requests = BTreeMap::new();
        {
            let mut sstmt = ledger
                .connection()
                .prepare("SELECT id, request FROM series WHERE leg = ?1 AND request IS NOT NULL")
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let srows = sstmt
                .query_map([&leg_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            for pair in srows.flatten() {
                pending_requests.insert(pair.0, pair.1);
            }
        }
        let waiting_for_jobs: Vec<String> = pending_requests.keys().cloned().collect();

        let handle = SessionHandle {
            leg: leg_id.clone(),
            tool: provider.clone(),
            tool_version,
            pid: 0,
            pgid: 0,
            session,
            clone: clone_dir.clone(),
            raw_stdout: PathBuf::new(),
            raw_stderr: PathBuf::new(),
            started_at,
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            pack_env: BTreeMap::new(),
        };

        out.insert(
            leg_id.clone(),
            ActiveLegRuntime {
                leg_id,
                question_id,
                question_kind: q_kind,
                question_class: q_class,
                provider,
                family,
                vendor_clearance,
                sealed_to,
                is_d17_lane: false,
                can_request_card: true,
                card_priority: 5,
                forbidden_forms: Vec::new(),
                target_override: None,
                base_id,
                base_commit,
                clone_dir,
                brief_text,
                brief_hash,
                handle,
                state: LegStateKind::Waiting,
                started_at,
                accumulated_agent_secs: agent_secs,
                running_since: None,
                running_since_mono: None,
                last_activity_at: now,
                last_activity_mono: now_mono,
                last_stream_bytes: 0,
                last_auto_snapshot_at: now,
                quota_before: Vec::new(),
                continuation_attempted: false,
                parked_waiting: true,
                waiting_for_jobs,
                done_accepted: true,
                last_commit,
                verdict_decisive_at: None,
                pending_requests,
            },
        );
    }

    Ok(out)
}

/// Hydrate questions that have already consumed their single free `HUNG` requeue from the ledger
/// so supervisor restarts do not grant unlimited free `HUNG` retries.
fn hydrate_hung_requeued_questions(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut hung_qs = BTreeSet::new();
    let mut leg_to_q: BTreeMap<String, String> = BTreeMap::new();
    for ev in ledger.all_events()? {
        match ev.event_type.as_str() {
            "leg.started" => {
                if let (Some(lid), Some(qid)) = (
                    ev.data.get("id").and_then(Value::as_str),
                    ev.data.get("question").and_then(Value::as_str),
                ) {
                    leg_to_q.insert(lid.to_string(), qid.to_string());
                }
            }
            "leg.ended" => {
                if ev.data.get("end_class").and_then(Value::as_str) == Some("HUNG") {
                    if let Some(lid) = ev.data.get("id").and_then(Value::as_str) {
                        if let Some(qid) = leg_to_q.get(lid) {
                            hung_qs.insert(qid.clone());
                        }
                    }
                }
            }
            "question.changed" => {
                // Owner reopen resets failures to 0 and clears prior HUNG requeue tracking.
                if ev.by == "owner" && ev.data.get("state").and_then(Value::as_str) == Some("open")
                {
                    if let Some(qid) = ev.data.get("id").and_then(Value::as_str) {
                        hung_qs.remove(qid);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(hung_qs)
}

/// Step 6 of `01-architecture.md` §8: terminate previous run's running/starting legs, snapshot their
/// clones (even if `pid.json` is missing, falling back to `$HX_WORK/legs/<leg_id>`), close them
/// as `lost`, and requeue ONLY `active`/`waiting` questions (NEVER resurrecting `closed`/`blocked`).
/// `waiting` legs are left untouched.
fn reconcile_previous_legs(
    home_dir: &Path,
    work_legs_dir: &Path,
    repo_dir: &Path,
    editable: &[String],
    ledger: &mut Ledger,
) -> Result<Vec<String>> {
    let rows: Vec<(String, String, String)> = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, question, base_commit FROM leg \
                 WHERE state IN ('starting', 'running') ORDER BY started_at ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let mapped = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        mapped
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
    };

    let mut reconciled = Vec::new();
    for (leg_id, question_id, base_commit) in rows {
        let pid_path = home_dir.join("legs").join(&leg_id).join("pid.json");
        let mut clone_dir = work_legs_dir.join(&leg_id);
        let mut commit_opt = None;

        if pid_path.exists() {
            if let Ok(raw) = fs::read_to_string(&pid_path) {
                if let Ok(rec) = serde_json::from_str::<LegPidRecord>(&raw) {
                    if is_process_group_alive(rec.pgid) {
                        let _ = stop_process_group(rec.pgid, StdDuration::from_millis(500));
                    }
                    clone_dir = rec.clone_dir;
                }
            }
            let _ = fs::remove_file(&pid_path);
        }

        // Always snapshot the clone if it exists, even if `pid.json` was missing!
        if clone_dir.exists() {
            if let Ok(SnapshotOutcome::Committed { commit, .. }) = snapshot_and_commit(
                repo_dir,
                &clone_dir,
                &leg_id,
                &base_commit,
                editable,
                SnapshotCause::End,
                Some(ledger),
                None,
            ) {
                commit_opt = Some(commit);
            }
        }

        let mut end_ev = json!({
            "id": leg_id,
            "state": "lost",
            "end_class": "ERROR",
        });
        if let Some(c) = commit_opt {
            end_ev["commit"] = json!(c);
        }
        ledger.append("leg.ended", "supervisor", end_ev)?;

        // Guard against resurrecting `closed` or `blocked` questions (or reopening a question
        // that still has another active/waiting leg!).
        let q_state: Option<String> = ledger
            .connection()
            .query_row(
                "SELECT state FROM question WHERE id = ?1",
                [&question_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let other_legs: i64 = ledger
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM leg \
                 WHERE question = ?1 AND id <> ?2 AND state IN ('starting', 'running', 'waiting')",
                params![&question_id, &leg_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if matches!(q_state.as_deref(), Some("active")) && other_legs == 0 {
            ledger.append(
                "question.changed",
                "supervisor",
                json!({
                    "id": question_id,
                    "state": "open",
                }),
            )?;
        }

        reconciled.push(leg_id);
    }

    Ok(reconciled)
}

fn restore_provider_state_from_ledger(
    provider: &str,
    ledger: &Ledger,
    pacer: &mut QuotaPacer,
) -> Result<()> {
    let Some(val) = ledger.get_state(&format!("provider:{provider}"))? else {
        return Ok(());
    };
    let state = val.get("state").and_then(Value::as_str).unwrap_or("open");
    let reason = val
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("persisted")
        .to_string();
    let until_dt = val
        .get("until")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));

    if let Some(rt) = pacer.provider_mut(provider) {
        if let Some(lim) = val.get("session_limit").and_then(Value::as_u64) {
            rt.session_limit = (lim as u32).max(1).min(rt.session_ceiling);
        }
        if let Some(streak) = val.get("throttle_streak").and_then(Value::as_u64) {
            rt.throttle_streak = streak as u32;
        }
        if let Some(streak) = val.get("unknown_quota_streak").and_then(Value::as_u64) {
            rt.unknown_quota_streak = streak as u32;
        }
        if let Some(ts) = val
            .get("last_throttle_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
        {
            rt.last_throttle_at = Some(ts);
        }
        if let Some(ts) = val
            .get("last_session_recovery_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
        {
            rt.last_session_recovery_at = Some(ts);
        }
        if let Some(arr) = val.get("held_kinds").and_then(Value::as_array) {
            for k in arr.iter().filter_map(Value::as_str) {
                if !k.is_empty() {
                    rt.held_kinds.insert(k.to_string());
                }
            }
        }
        match state {
            "closed" => {
                if let Some(until) = until_dt {
                    let close_reason = if reason.eq_ignore_ascii_case("throttle") {
                        CloseReason::Throttle
                    } else {
                        CloseReason::Quota
                    };
                    rt.state = ProviderState::Closed {
                        until,
                        reason: close_reason,
                    };
                }
            }
            "paced" => {
                if let Some(until) = until_dt {
                    let window = reason
                        .strip_prefix("over_pace:")
                        .unwrap_or("week")
                        .to_string();
                    rt.state = ProviderState::Paced { until, window };
                }
            }
            "quarantined" => {
                rt.state = ProviderState::Quarantined { reason };
            }
            "disabled" => {
                rt.state = ProviderState::Disabled { reason };
            }
            _ => {}
        }
    }
    Ok(())
}

/// Applies preflight refusal consequences (quarantine on version drift, billing/auth alerts).
/// Returns `true` if a new alert was emitted.
fn handle_preflight_failure<S: AlertSink>(
    provider: &str,
    reason: PreflightRefusalReason,
    now: DateTime<Utc>,
    pacer: &mut QuotaPacer,
    ledger: &mut Ledger,
    alerts: &mut AlertDispatcher<S>,
) -> Result<bool> {
    if reason.should_quarantine()
        && pacer
            .quarantine_provider(provider, reason.as_str())
            .is_some()
    {
        if let Some(ev) = pacer
            .provider(provider)
            .map(enriched_provider_changed_event)
        {
            ledger.append("provider.changed", "runner", ev)?;
        }
    }
    let code = match reason {
        PreflightRefusalReason::ApiKeyPresent
        | PreflightRefusalReason::OverflowNotAttested
        | PreflightRefusalReason::BareFlagForbidden => Some(AlertCode::BillingGuard),
        PreflightRefusalReason::VersionChanged => Some(AlertCode::ToolVersionChanged),
        PreflightRefusalReason::NotSignedIn => Some(AlertCode::SignInLost),
        _ => None,
    };
    if let Some(c) = code {
        let out = alerts.emit(c, Some(provider), now, Some(ledger))?;
        return Ok(!matches!(
            out,
            crate::alerts::AlertDispatchOutcome::Deduplicated
        ));
    }
    Ok(false)
}

fn query_latest_ended_leg(
    ledger: &Ledger,
    question_id: &str,
) -> Result<Option<(String, String, Option<String>)>> {
    ledger
        .connection()
        .query_row(
            "SELECT id, COALESCE(end_class, 'OK'), commit_hash FROM leg \
             WHERE question = ?1 AND state IN ('closed', 'lost') \
             ORDER BY ended_at DESC, id DESC LIMIT 1",
            [question_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

#[allow(clippy::type_complexity)]
fn query_latest_ended_leg_with_provider(
    ledger: &Ledger,
    question_id: &str,
) -> Result<Option<(String, String, Option<String>, Option<String>)>> {
    ledger
        .connection()
        .query_row(
            "SELECT id, COALESCE(end_class, 'OK'), commit_hash, \
                    CASE WHEN state = 'lost' THEN provider ELSE NULL END \
             FROM leg \
             WHERE question = ?1 AND state IN ('closed', 'lost') \
             ORDER BY ended_at DESC, id DESC LIMIT 1",
            [question_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

fn query_question_sealed_to(ledger: &Ledger, question_id: &str) -> Result<Option<String>> {
    ledger
        .connection()
        .query_row(
            "SELECT sealed_to FROM question WHERE id = ?1",
            [question_id],
            |r| r.get(0),
        )
        .optional()
        .map(|opt| opt.flatten())
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

fn resolve_base_for_question(
    ledger: &Ledger,
    question_id: &str,
    q_kind: &str,
    q_class: &str,
) -> Result<(String, String)> {
    let q_base: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT base FROM question WHERE id = ?1",
            [question_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .flatten();

    if let Some(bid) = q_base {
        let row: Option<(String, String)> = ledger
            .connection()
            .query_row(
                "SELECT id, commit_hash FROM base WHERE id = ?1",
                [&bid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if let Some(pair) = row {
            return Ok(pair);
        }
    }

    if q_kind == "lift" || q_class == "open" {
        let open_base: Option<(String, String)> = ledger
            .connection()
            .query_row(
                "SELECT id, commit_hash FROM base WHERE class = 'open' ORDER BY since DESC, id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if let Some(pair) = open_base {
            return Ok(pair);
        }
    }

    ledger
        .latest_base()?
        .map(|(bid, bcommit, _, _)| (bid, bcommit))
        .ok_or_else(|| {
            BenchError::InvalidJob("no base recorded in ledger before leg dispatch".to_string())
        })
}

fn capture_raw_board_snapshot(ledger: &Ledger) -> Result<Vec<BoardEntry>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT l.question, q.kind, q.pool, l.family, l.state \
             FROM leg l JOIN question q ON l.question = q.id \
             WHERE l.state IN ('starting', 'running', 'waiting') \
             ORDER BY l.question ASC, l.family ASC, l.id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(BoardEntry {
                question: r.get(0)?,
                kind: r.get(1)?,
                pool: r.get(2)?,
                family: r.get(3)?,
                state: r.get(4)?,
            })
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(rows)
}

fn verify_commit_exists(repo: &Path, commit: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", &format!("{commit}^{{commit}}")])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git_diff_commits(repo: &Path, base: &str, commit: &str) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", base, commit])
        .stdin(Stdio::null())
        .output()?;
    Ok(out.stdout)
}

/// Simple `HostClock` backed by a `hx_adapters::Clock` for wall time + synchronized monotonic time
/// (so advancing `TestClock` normally does NOT look like a wall-clock jump!).
pub struct TestHostClockBridge {
    clock: Arc<dyn Clock>,
    start: DateTime<Utc>,
    wall_jump_offset: std::sync::Mutex<Duration>,
}

impl TestHostClockBridge {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        let start = clock.now();
        Self {
            clock,
            start,
            wall_jump_offset: std::sync::Mutex::new(Duration::zero()),
        }
    }

    /// Injects an independent wall-clock jump (simulating host sleep / NTP step without monotonic advance).
    pub fn inject_wall_jump(&self, delta: Duration) {
        let mut g = self.wall_jump_offset.lock().expect("wall_jump_offset lock");
        *g += delta;
    }
}

impl HostClock for TestHostClockBridge {
    fn wall_now(&self) -> DateTime<Utc> {
        let off = *self.wall_jump_offset.lock().expect("wall_jump_offset lock");
        self.clock.now() + off
    }

    fn monotonic_now(&self) -> StdDuration {
        let elapsed_ms = (self.clock.now() - self.start).num_milliseconds().max(0) as u64;
        StdDuration::from_millis(elapsed_ms)
    }
}
