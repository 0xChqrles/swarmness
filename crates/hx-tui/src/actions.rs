//! Everything the owner can make happen from the screen, as plain values.
//!
//! A decision goes through [`send_owner_command`]: applied by the supervisor when it runs, or
//! under its lock when it does not, so the ledger keeps one writer (D1). Each value names the
//! exact record, and the exact hash where something would leave the machine, that the owner was
//! looking at. No verdict can be written from here, and no vendor tool is started.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Utc};
use hx_adapters::clock::SystemClock;
use hx_bench::common::BenchError;
use hx_bench::debrief::{run_leg_debrief, DebriefTurn};
use hx_bench::morning::is_supervisor_running;
use hx_bench::owner_decisions::OwnerDecision;
use hx_bench::strategist_runner::{StrategistRunner, StrategistRunnerConfig};
use hx_bench::supervisor::{send_owner_command, OwnerCommand, SupervisorLock};
use hx_core::{Ledger, StrategistMode};
use thiserror::Error;

use crate::data::{Approval, BlindPair};
use crate::demo::{simulate_demo_tick, DemoDebriefRunner, DemoStrategistRunner};
use crate::text::{capital, count};

#[derive(Debug, Error)]
pub enum TuiError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Core(#[from] hx_core::HxCoreError),
    #[error("{0}")]
    Bench(#[from] BenchError),
    #[error("{0}")]
    Release(#[from] hx_release::ReleaseError),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Message(String),
}

pub type TuiResult<T> = Result<T, TuiError>;

/// How long a running supervisor may take to answer.
const ANSWER: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Left,
    Right,
    Tie,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    AcceptProposal {
        id: String,
    },
    RejectProposal {
        id: String,
        reason: String,
    },
    Approve(Approval),
    /// Declines what is staged, or takes back an approval.
    Decline(Approval),
    Rate {
        pair: BlindPair,
        pick: Pick,
        seconds: u64,
    },
    Lease {
        hours: i64,
    },
    EndLease,
    Pause,
    Resume,
    Drain,
    Stop,
    ClearStop,
    StrategistOn {
        goal: String,
        on: bool,
    },
    StrategistMode {
        goal: String,
        mode: StrategistMode,
    },
    StrategistRestart {
        goal: String,
        provider: String,
    },
    SlotShare {
        slot: String,
        pct: f64,
    },
    SlotOn {
        slot: String,
        on: bool,
    },
    Fleet {
        max: u32,
    },
    Pin {
        question: String,
        off: bool,
    },
    Reopen {
        target: String,
        reason: String,
    },
    /// Demo only: the two conversations and the clock.
    Talk {
        goal: String,
        provider: String,
        text: String,
    },
    Debrief {
        leg: String,
        text: String,
    },
    DemoTick {
        n: u64,
    },
}

impl Act {
    /// What pressing Enter will do, said before it is done.
    pub fn consequence(&self) -> String {
        match self {
            Self::AcceptProposal { id } => format!("Accept {id}: the swarm takes it up"),
            Self::RejectProposal { id, .. } => format!("Decline {id}"),
            Self::Approve(Approval::Release(r)) => {
                format!("Approve {}: it may be sent in the next 24 h", r.id)
            }
            Self::Approve(Approval::Action(a)) => {
                format!("Approve {}: it may be done in the next 24 h", a.id)
            }
            Self::Decline(a) if a.is_approved() => format!("Take back the approval of {}", a.id()),
            Self::Decline(a) => format!("Decline {}: it will not be sent", a.id()),
            Self::Rate { pick, .. } => match pick {
                Pick::Left => "Prefer the left one".to_string(),
                Pick::Right => "Prefer the right one".to_string(),
                Pick::Tie => "Call it a tie".to_string(),
            },
            Self::Lease { hours } => format!("Lease of {hours} h from now, in place of the last"),
            Self::EndLease => "End the lease: no new leg starts".to_string(),
            Self::Pause => "Pause: legs at work finish, no new one starts".to_string(),
            Self::Resume => "Resume: new legs may start".to_string(),
            Self::Drain => "Drain: finish what runs, then rest".to_string(),
            Self::Stop => "Stop everything: legs are ended and nothing starts".to_string(),
            Self::ClearStop => "Clear the stop. This also clears a pause and a drain".to_string(),
            Self::StrategistOn { on: true, .. } => "Turn the strategist on".to_string(),
            Self::StrategistOn { .. } => "Turn the strategist off".to_string(),
            Self::StrategistMode {
                mode: StrategistMode::File,
                ..
            } => "Up to 4 questions a day without asking you: the strategist files them itself"
                .to_string(),
            Self::StrategistMode { .. } => "Have the strategist ask you first".to_string(),
            Self::StrategistRestart { .. } => {
                "Forget the conversation and start the strategist again from its notebook"
                    .to_string()
            }
            Self::SlotShare { slot, pct } => format!("Limit {slot} to {pct:.0} % of each window"),
            Self::SlotOn { slot, on: true } => format!("Turn {slot} on"),
            Self::SlotOn { slot, .. } => format!("Turn {slot} off: no new leg uses it"),
            Self::Fleet { max } => format!("Allow {max} legs at once"),
            Self::Pin {
                question,
                off: false,
            } => format!("Pin {question}: it goes first"),
            Self::Pin { question, .. } => format!("Unpin {question}"),
            Self::Reopen { target, .. } => format!("Reopen {target}"),
            Self::Talk { .. } => "Send to the strategist".to_string(),
            Self::Debrief { leg, .. } => format!("Send to {leg}"),
            Self::DemoTick { .. } => "Move the demo on".to_string(),
        }
    }

    /// What is happening while the answer is on its way.
    pub fn progress(&self) -> &'static str {
        match self {
            Self::Talk { .. } => "The strategist is thinking",
            Self::Debrief { .. } => "The leg is thinking",
            Self::Stop => "Stopping: STOP is in place, waiting for the harness",
            Self::DemoTick { .. } => "Moving the demo on",
            _ => "Recording",
        }
    }

    /// What was just recorded, in the words the owner was asked with.
    fn done(&self, answer: String) -> String {
        match self {
            Self::AcceptProposal { .. } => "Accepted: the swarm takes it up".to_string(),
            Self::RejectProposal { id, .. } => format!("{id} declined"),
            Self::Approve(a) => format!("{} approved for 24 h", a.id()),
            Self::Decline(a) if a.is_approved() => format!("Approval of {} taken back", a.id()),
            Self::Decline(a) => format!("{} declined: it will not be sent", a.id()),
            Self::Rate { .. } => "Rated".to_string(),
            Self::Lease { hours } => {
                let end = Local::now() + chrono::Duration::hours(*hours);
                let day = if *hours >= 24 { "%a %H:%M" } else { "%H:%M" };
                format!("Lease of {hours} h, until {}", end.format(day))
            }
            Self::EndLease => "Lease ended: no new leg starts".to_string(),
            Self::Pause => "Paused: legs at work finish, no new one starts".to_string(),
            Self::Resume => "Resumed: new legs may start".to_string(),
            Self::Drain => "Draining: what runs will finish, then the swarm rests".to_string(),
            Self::Stop => "Everything is stopped. S clears it".to_string(),
            Self::ClearStop => "The stop is cleared".to_string(),
            Self::StrategistOn { on: true, .. } => "The strategist is on".to_string(),
            Self::StrategistOn { .. } => "The strategist is off".to_string(),
            Self::SlotOn { slot, on } => format!("{slot} is {}", if *on { "on" } else { "off" }),
            Self::SlotShare { slot, pct } => {
                format!("{slot} may use {pct:.0} % of each window")
            }
            Self::Fleet { max } => format!("Up to {} at once", count(*max as usize, "leg")),
            Self::Pin {
                question,
                off: false,
            } => format!("{question} goes first"),
            Self::Pin { question, .. } => format!("{question} is no longer pinned"),
            // The answer names a record that did not exist before.
            _ => capital(&answer),
        }
    }
}

fn decide(decision: OwnerDecision) -> OwnerCommand {
    OwnerCommand::Decide { decision }
}

/// Carries out `act`. Blocks until it is recorded or refused: call it off the drawing thread.
pub fn run(home: &Path, demo: bool, act: &Act) -> TuiResult<String> {
    if !crate::data::is_initialized(home) {
        return Err(TuiError::Message(
            "there is no ledger here yet, so there is nothing to change".to_string(),
        ));
    }
    let command = match act.clone() {
        Act::AcceptProposal { id } => decide(OwnerDecision::AcceptProposal { id }),
        Act::RejectProposal { id, reason } => decide(OwnerDecision::RejectProposal {
            id,
            reason: Some(reason),
        }),
        Act::Approve(Approval::Action(a)) => decide(OwnerDecision::ApproveAction {
            id: a.id,
            payload: a.payload,
        }),
        Act::Approve(Approval::Release(r)) => decide(OwnerDecision::ApproveRelease {
            id: r.id,
            tree: r.tree,
        }),
        Act::Decline(Approval::Action(a)) => decide(OwnerDecision::DeclineAction {
            id: a.id,
            payload: a.payload,
        }),
        Act::Decline(Approval::Release(r)) => decide(OwnerDecision::DeclineRelease {
            id: r.id,
            tree: r.tree,
        }),
        Act::Rate {
            pair,
            pick,
            seconds,
        } => decide(OwnerDecision::Rate {
            choice: match (pick, pair.left_is_a) {
                (Pick::Tie, _) => "tie",
                (Pick::Left, true) | (Pick::Right, false) => "a",
                _ => "b",
            }
            .to_string(),
            set: pair.set,
            pair: pair.pair,
            use_kind: pair.use_kind,
            goal: pair.goal,
            seconds,
        }),
        Act::Lease { hours } => OwnerCommand::Lease {
            duration_secs: Some(hours * 3600),
            off: false,
        },
        Act::EndLease => OwnerCommand::Lease {
            duration_secs: None,
            off: true,
        },
        Act::Pause => OwnerCommand::Pause { provider: None },
        // Resuming removes the STOP file too. Only the owner who saw it may do that.
        Act::Resume if home.join("STOP").exists() => {
            return Err(TuiError::Message(
                "everything is stopped; clear the stop first".to_string(),
            ));
        }
        Act::Resume | Act::ClearStop => OwnerCommand::Resume { provider: None },
        Act::Drain => OwnerCommand::Drain,
        Act::Stop => OwnerCommand::Stop,
        Act::StrategistOn { goal, on } => {
            decide(OwnerDecision::StrategistEnabled { goal, enabled: on })
        }
        Act::StrategistMode { goal, mode } => decide(OwnerDecision::StrategistMode { goal, mode }),
        Act::SlotShare { slot, pct } => decide(OwnerDecision::SlotShare { slot, pct }),
        Act::SlotOn { slot, on } => decide(OwnerDecision::SlotEnabled { slot, enabled: on }),
        Act::Fleet { max } => decide(OwnerDecision::FleetMaxLegs { max }),
        Act::Pin { question, off } => OwnerCommand::Pin {
            question_id: question,
            off,
        },
        Act::Reopen { target, reason } => OwnerCommand::Reopen {
            target_id: target,
            reason,
        },
        Act::StrategistRestart { goal, provider } => {
            let (_lock, mut ledger) = open_for_write(home)?;
            strategist().reset_strategist_session(
                &mut ledger,
                &goal,
                &provider,
                "owner-tui",
                "0.1.0",
            )?;
            return Ok("The strategist starts again from its notebook".to_string());
        }
        Act::Talk { .. } | Act::Debrief { .. } | Act::DemoTick { .. } if !demo => {
            return Err(TuiError::Message(
                "stub conversations exist in the demo only".to_string(),
            ));
        }
        Act::Talk {
            goal,
            provider,
            text,
        } => {
            let (_lock, mut ledger) = open_for_write(home)?;
            strategist().run_talk(
                home,
                &mut ledger,
                &goal,
                &provider,
                "tui-stub-strategist",
                "0.1.0-stub",
                &text,
                &DemoStrategistRunner,
                None,
            )?;
            return Ok("The strategist answered".to_string());
        }
        Act::Debrief { leg, text } => {
            let (_lock, mut ledger) = open_for_write(home)?;
            let stub = DemoDebriefRunner::for_leg(home, &leg);
            run_leg_debrief(
                home,
                &mut ledger,
                &leg,
                &stub,
                &[DebriefTurn::with_minutes(text, 1.5)],
            )?;
            return Ok(format!("{leg} answered"));
        }
        Act::DemoTick { n } => return simulate_demo_tick(home, n),
    };
    let answer = send_owner_command(home, command, Utc::now(), ANSWER)?;
    if answer.ok {
        Ok(act.done(answer.message))
    } else {
        Err(TuiError::Message(answer.message))
    }
}

fn strategist() -> StrategistRunner {
    StrategistRunner::new(StrategistRunnerConfig::default(), Arc::new(SystemClock))
}

/// The ledger, under the supervisor's own lock.
fn open_for_write(home: &Path) -> TuiResult<(SupervisorLock, Ledger)> {
    let busy =
        || TuiError::Message("the harness holds the ledger: it has to be ended first".to_string());
    if is_supervisor_running(home) {
        return Err(busy());
    }
    let lock = SupervisorLock::acquire(home).map_err(|e| match e {
        BenchError::SupervisorAlreadyRunning => busy(),
        other => other.into(),
    })?;
    Ok((lock, Ledger::open(home)?))
}
