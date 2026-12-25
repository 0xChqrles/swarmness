//! Real ledger mutation handlers invoked by Mission Control owner interactions.
//!
//! Safety invariants:
//! - Every decision uses `by = "owner"` and delegates directly to `hx_core`, `hx_bench`, `hx_release`.
//! - NEVER edits verdicts or weakens privacy/embargo/clearance walls.
//! - NEVER invokes a live vendor plan unattended (Strategist & Debrief use safe stub runners).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use hx_adapters::clock::SystemClock;
use hx_bench::common::BenchError;
use hx_bench::debrief::{run_leg_debrief, DebriefResult, DebriefTurn, StubDebriefRunner};
use hx_bench::morning::is_supervisor_running;
use hx_bench::strategist_runner::{
    StrategistRunner, StrategistRunnerConfig, StrategistWakeupReport,
};
use hx_bench::supervisor::{remove_stop_file, send_owner_command, OwnerCommand, SupervisorLock};
use hx_core::{
    accept_proposal, load_fleet_config, reject_proposal, set_fleet_config, set_slot_enabled,
    set_slot_share_pct, set_strategist_enabled, set_strategist_mode, Ledger, StrategistMode,
};
use hx_release::actuator::{approve_action, revoke_action_approval};
use hx_release::approval::{approve_tree, revoke_approval};
use serde_json::json;
use thiserror::Error;

use crate::data::{BlindRatePair, PendingApproval};
use crate::demo::DemoStrategistRunner;

#[derive(Debug, Error)]
pub enum TuiError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Core error: {0}")]
    Core(#[from] hx_core::HxCoreError),
    #[error("Bench error: {0}")]
    Bench(#[from] hx_bench::common::BenchError),
    #[error("Release error: {0}")]
    Release(#[from] hx_release::ReleaseError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Message(String),
}

pub type TuiResult<T> = std::result::Result<T, TuiError>;

/// Acquires the exclusive `SupervisorLock` before opening `Ledger` read-write so TUI mutations
/// NEVER race with a live supervisor (D1 single-writer invariant).
fn open_ledger_for_write(home: &Path) -> TuiResult<(SupervisorLock, Ledger)> {
    if is_supervisor_running(home) {
        return Err(TuiError::Message(
            "Supervisor is live — direct ledger write refused (D1 single-writer). Pause/stop supervisor or use owner control commands."
                .to_string(),
        ));
    }
    let lock = match SupervisorLock::acquire(home) {
        Ok(l) => l,
        Err(BenchError::SupervisorAlreadyRunning) => {
            return Err(TuiError::Message(
                "Supervisor lock is held — direct ledger write refused (D1 single-writer)."
                    .to_string(),
            ));
        }
        Err(e) => return Err(TuiError::Bench(e)),
    };
    let ledger = Ledger::open(home)?;
    Ok((lock, ledger))
}

/// Accepts a staged strategist proposal (`by = "owner"`).
pub fn action_accept_proposal(home: &Path, proposal_id: &str) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let accepted = accept_proposal(&mut ledger, proposal_id, "owner")?;
    if let Some(ref rid) = accepted.rule_id {
        Ok(format!(
            "Accepted {} -> routing rule {} (route)",
            accepted.proposal_id, rid
        ))
    } else {
        Ok(format!(
            "Accepted {} -> {} ({})",
            accepted.proposal_id,
            accepted.question_id,
            accepted.action.as_str()
        ))
    }
}

/// Rejects a staged strategist proposal with an optional owner reason (`by = "owner"`).
pub fn action_reject_proposal(
    home: &Path,
    proposal_id: &str,
    reason: Option<&str>,
) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let cleaned = reason.map(str::trim).filter(|s| !s.is_empty());
    reject_proposal(&mut ledger, proposal_id, cleaned, "owner")?;
    Ok(format!(
        "Rejected {}{}",
        proposal_id,
        cleaned.map(|r| format!(" ({r})")).unwrap_or_default()
    ))
}

/// Approves a staged action or release (`by = "owner"`, default 24h expiry).
pub fn action_approve_pending(home: &Path, item: &PendingApproval) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let now = Utc::now();
    let expires = now + Duration::hours(24);
    match item {
        PendingApproval::Action(a) => {
            approve_action(&mut ledger, "owner", &a.id, &a.payload, expires, now)?;
            Ok(format!("Approved action {} (+24h)", a.id))
        }
        PendingApproval::Release(r) => {
            approve_tree(&mut ledger, "owner", &r.id, &r.tree, expires, None, now)?;
            Ok(format!("Approved release {} (+24h)", r.id))
        }
    }
}

/// Declines or revokes a pending action or release approval (`by = "owner"`).
pub fn action_decline_pending(home: &Path, item: &PendingApproval) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    match item {
        PendingApproval::Action(a) => {
            if a.state == hx_release::actuator::ActionState::Approved {
                revoke_action_approval(&mut ledger, "owner", &a.id, "declined in TUI")?;
                Ok(format!("Revoked approval on action {}", a.id))
            } else {
                ledger.append(
                    "action.changed",
                    "release",
                    json!({
                        "id": a.id,
                        "goal": a.goal,
                        "type": a.action_type,
                        "mode": a.mode.as_str(),
                        "payload": a.payload,
                        "state": "refused",
                        "reason": "declined by owner in TUI",
                        "canary": a.canary,
                    }),
                )?;
                Ok(format!("Declined staged action {}", a.id))
            }
        }
        PendingApproval::Release(r) => {
            if r.state.as_str() == "approved" {
                revoke_approval(&mut ledger, "owner", &r.id, &r.tree, "declined in TUI")?;
                Ok(format!("Revoked approval on release {}", r.id))
            } else {
                ledger.append(
                    "release.changed",
                    "owner",
                    json!({
                        "id": r.id,
                        "tree": r.tree,
                        "state": "refused",
                        "reason": "declined by owner in TUI",
                    }),
                )?;
                Ok(format!("Declined staged release {}", r.id))
            }
        }
    }
}

/// Records one blind A/B owner rating (`rating.recorded`, `by = "owner"`).
///
/// `pick` must be `"left"`, `"right"`, or `"tie"`. Translates orientation cleanly via `left_is_a`.
pub fn action_record_blind_rating(
    home: &Path,
    pair: &BlindRatePair,
    pick: &str,
) -> TuiResult<String> {
    let choice_str = match pick {
        "left" => {
            if pair.left_is_a {
                "a"
            } else {
                "b"
            }
        }
        "right" => {
            if pair.left_is_a {
                "b"
            } else {
                "a"
            }
        }
        _ => "tie",
    };

    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let mut payload = json!({
        "set": pair.set_id,
        "pair": pair.pair_id,
        "choice": choice_str,
        "use": pair.use_kind,
        "seconds": 90,
    });
    if let Some(ref gid) = pair.goal_id {
        payload["goal"] = json!(gid);
    }
    ledger.append("rating.recorded", "owner", payload)?;

    let label = match pick {
        "left" => "Candidate A (Left)",
        "right" => "Candidate B (Right)",
        _ => "Tie",
    };
    Ok(format!("Recorded blind vote: {label} ({})", pair.pair_id))
}

/// Sends an interactive owner message to the goal's persistent strategist using the safe offline
/// stub runner in `--demo` mode ONLY. Outside `--demo`, refuses to avoid polluting real ledgers
/// with fake stub runs and directs the owner to `hx talk`.
pub fn action_strategist_talk(
    home: &Path,
    goal_id: &str,
    provider: &str,
    owner_prompt: &str,
    demo_mode: bool,
) -> TuiResult<StrategistWakeupReport> {
    if !demo_mode {
        return Err(TuiError::Message(
            "Stub strategist talk is disabled on real HX_HOME — run `hx talk` from your terminal (or launch `hx tui --demo`)."
                .to_string(),
        ));
    }
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let clock = Arc::new(SystemClock);
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock);
    let stub = DemoStrategistRunner;
    let report = runner.run_talk(
        home,
        &mut ledger,
        goal_id,
        provider,
        "tui-stub-strategist",
        "0.1.0-stub",
        owner_prompt,
        &stub,
        None,
    )?;
    Ok(report)
}

/// Toggles strategist enabled/disabled for `goal_id` (`by = "owner"`).
pub fn action_toggle_strategist_enabled(
    home: &Path,
    goal_id: &str,
    currently_enabled: bool,
) -> TuiResult<bool> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let next = !currently_enabled;
    set_strategist_enabled(&mut ledger, goal_id, next, "owner")?;
    Ok(next)
}

/// Toggles strategist authority mode between `propose` and `file` (`by = "owner"`).
pub fn action_toggle_strategist_mode(
    home: &Path,
    goal_id: &str,
    current_mode: StrategistMode,
) -> TuiResult<StrategistMode> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let next = match current_mode {
        StrategistMode::Propose => StrategistMode::File,
        StrategistMode::File => StrategistMode::Propose,
    };
    set_strategist_mode(&mut ledger, goal_id, next, "owner")?;
    Ok(next)
}

/// Compacts and resets the strategist's rolling session from its ledger-anchored notebook.
pub fn action_reset_strategist_notebook(
    home: &Path,
    goal_id: &str,
    provider: &str,
) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let clock = Arc::new(SystemClock);
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock);
    let hash =
        runner.reset_strategist_session(&mut ledger, goal_id, provider, "owner-tui", "0.1.0")?;
    Ok(hash)
}

/// Runs an isolated 1-on-1 read-only leg debrief via `hx_bench::debrief::run_leg_debrief`
/// with the safe offline `StubDebriefRunner` in `--demo` mode ONLY.
///
/// Outside `--demo`, refuses to avoid polluting real ledgers with fake stub transcripts and
/// directs the owner to `hx leg debrief <id>`.
pub fn action_run_leg_debrief(
    home: &Path,
    leg_id: &str,
    prompt: &str,
    demo_mode: bool,
) -> TuiResult<DebriefResult> {
    if !demo_mode {
        return Err(TuiError::Message(format!(
            "Stub debrief is disabled on real HX_HOME — run `hx leg debrief {leg_id}` from your terminal (or launch `hx tui --demo`)."
        )));
    }
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let runner = StubDebriefRunner::new(["claude", "codex", "agy"]).with_reply_prefix("debrief");
    let turns = vec![DebriefTurn::with_minutes(prompt, 1.5)];
    let res = run_leg_debrief(home, &mut ledger, leg_id, &runner, &turns)?;
    Ok(res)
}

/// Updates a subscription slot's `%` quota cap (`0..=100`, `by = "owner"`), guarded by
/// `SupervisorLock::acquire`.
pub fn action_set_slot_share_pct(home: &Path, slot_id: &str, pct: f64) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let clamped = pct.clamp(0.0, 100.0);
    set_slot_share_pct(&mut ledger, slot_id, clamped, "owner")?;
    Ok(format!("{slot_id} quota cap -> {clamped:.0}%"))
}

/// Enables or disables a subscription slot (`by = "owner"`), guarded by `SupervisorLock::acquire`.
pub fn action_toggle_slot_enabled(home: &Path, slot_id: &str, enabled: bool) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    set_slot_enabled(&mut ledger, slot_id, enabled, "owner")?;
    Ok(format!(
        "{slot_id} {}",
        if enabled { "enabled" } else { "disabled" }
    ))
}

/// Sets the fleet-wide concurrent leg ceiling (`1..=16`, `by = "owner"`), guarded by
/// `SupervisorLock::acquire`.
pub fn action_set_fleet_max_legs(home: &Path, max_legs: u32) -> TuiResult<String> {
    let (_lock, mut ledger) = open_ledger_for_write(home)?;
    let mut cfg = load_fleet_config(&ledger)?;
    cfg.max_total_legs = max_legs.clamp(1, 16);
    set_fleet_config(&mut ledger, &cfg, "owner")?;
    Ok(format!("Fleet max_total_legs -> {}", cfg.max_total_legs))
}

/// Extends the owner lease by +12 hours.
pub fn action_extend_lease_12h(home: &Path) -> TuiResult<String> {
    let resp = send_owner_command(
        home,
        OwnerCommand::Lease {
            duration_secs: Some(12 * 3600),
            off: false,
        },
        Utc::now(),
        StdDuration::from_secs(5),
    )?;
    if !resp.ok {
        return Err(TuiError::Message(resp.message));
    }
    Ok(resp.message)
}

/// Toggles global pause / resume via `send_owner_command`.
pub fn action_toggle_pause(home: &Path, currently_paused: bool) -> TuiResult<String> {
    let cmd = if currently_paused {
        OwnerCommand::Resume { provider: None }
    } else {
        OwnerCommand::Pause { provider: None }
    };
    let resp = send_owner_command(home, cmd, Utc::now(), StdDuration::from_secs(5))?;
    if !resp.ok {
        return Err(TuiError::Message(resp.message));
    }
    Ok(resp.message)
}

/// Toggles `$HX_HOME/STOP` file cleanly (writing STOP via `OwnerCommand::Stop` or clearing via
/// `remove_stop_file` + `OwnerCommand::Resume`).
pub fn action_toggle_stop(home: &Path, stop_present: bool) -> TuiResult<String> {
    if stop_present {
        let _ = remove_stop_file(home)?;
        let resp = send_owner_command(
            home,
            OwnerCommand::Resume { provider: None },
            Utc::now(),
            StdDuration::from_secs(5),
        )?;
        if !resp.ok {
            return Err(TuiError::Message(resp.message));
        }
        Ok(format!("STOP cleared ({})", resp.message))
    } else {
        let resp = send_owner_command(
            home,
            OwnerCommand::Stop,
            Utc::now(),
            StdDuration::from_secs(5),
        )?;
        if !resp.ok {
            return Err(TuiError::Message(resp.message));
        }
        Ok(format!("STOP engaged ({})", resp.message))
    }
}
