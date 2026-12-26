//! Owner decisions carried by the control channel (`docs/spec/01-architecture.md` §4.2).
//!
//! A decision made while the supervisor runs travels as a request file, like a lease or a pause,
//! and is applied by the one writer of the ledger (D1). With the supervisor down the same code
//! runs under its lock. A refusal is an answer, never an error: the supervisor's loop must not
//! end because an owner accepted a proposal twice.

use chrono::{DateTime, Duration, Utc};
use hx_core::keeper::{self, messages, Message, Who, GOAL};
use hx_core::{
    accept_proposal, close_charter, load_fleet_config, reject_proposal, set_fleet_config,
    set_slot_enabled, set_slot_share_pct, set_strategist_enabled, set_strategist_mode,
    CharterState, Ledger, StrategistMode,
};
use hx_release::actuator::{approve_action, load_action, revoke_action_approval, ActionState};
use hx_release::approval::{approve_tree, revoke_approval};
use hx_release::controller::load_release;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// How long an approval given from an owner's screen holds.
pub const APPROVAL_HOURS: i64 = 24;

/// The most legs at once that the owner's screen proposes. The command line may ask for more.
pub const MOST_LEGS: u32 = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum OwnerDecision {
    AcceptProposal {
        id: String,
    },
    RejectProposal {
        id: String,
        reason: Option<String>,
    },
    /// Approves exactly the payload the owner was shown.
    ApproveAction {
        id: String,
        payload: String,
    },
    DeclineAction {
        id: String,
        payload: String,
    },
    /// Approves exactly the tree the owner was shown.
    ApproveRelease {
        id: String,
        tree: String,
    },
    DeclineRelease {
        id: String,
        tree: String,
    },
    /// One blind rating. `choice` is `a`, `b` or `tie`, already turned back from left and right.
    Rate {
        set: String,
        pair: String,
        choice: String,
        use_kind: String,
        goal: Option<String>,
        seconds: u64,
    },
    StrategistEnabled {
        goal: String,
        enabled: bool,
    },
    StrategistMode {
        goal: String,
        mode: StrategistMode,
    },
    SlotShare {
        slot: String,
        pct: f64,
    },
    SlotEnabled {
        slot: String,
        enabled: bool,
    },
    FleetMaxLegs {
        max: u32,
    },
    /// Words to the keeper of the goal.
    Say {
        text: String,
        /// The owner goes back: this stands in place of their message with this id, or of the goal.
        #[serde(default)]
        instead_of: Option<String>,
    },
    /// Ends the goal. Only the owner does.
    End,
}

type Applied = std::result::Result<String, Box<dyn std::error::Error>>;

/// Applies one decision as the owner. `Err` carries the reason of a refusal, in words.
pub fn apply_owner_decision(
    ledger: &mut Ledger,
    decision: &OwnerDecision,
    now: DateTime<Utc>,
) -> std::result::Result<String, String> {
    apply(ledger, decision, now).map_err(|e| e.to_string())
}

fn apply(ledger: &mut Ledger, decision: &OwnerDecision, now: DateTime<Utc>) -> Applied {
    let until = now + Duration::hours(APPROVAL_HOURS);
    Ok(match decision {
        OwnerDecision::AcceptProposal { id } => {
            let done = accept_proposal(ledger, id, "owner")?;
            match done.rule_id {
                Some(rule) => format!("{id} accepted: routing rule {rule} is active"),
                None => format!(
                    "{id} accepted: {} {}",
                    done.action.as_str(),
                    done.question_id
                ),
            }
        }
        OwnerDecision::RejectProposal { id, reason } => {
            let reason = reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
            reject_proposal(ledger, id, reason, "owner")?;
            format!("{id} rejected")
        }
        OwnerDecision::ApproveAction { id, payload } => {
            approve_action(ledger, "owner", id, payload, until, now)?;
            format!("{id} approved for {APPROVAL_HOURS} h")
        }
        OwnerDecision::DeclineAction { id, payload } => {
            let action = load_action(ledger, id)?.ok_or_else(|| format!("{id} not found"))?;
            if action.payload != *payload {
                return Err(format!("{id} changed since it was shown").into());
            }
            match action.state {
                ActionState::Approved => {
                    revoke_action_approval(ledger, "owner", id, "revoked by owner")?;
                    format!("approval of {id} revoked")
                }
                ActionState::Staged => {
                    ledger.append(
                        "action.changed",
                        "release",
                        json!({
                            "id": action.id,
                            "goal": action.goal,
                            "type": action.action_type,
                            "mode": action.mode.as_str(),
                            "payload": action.payload,
                            "state": "refused",
                            "reason": "declined by owner",
                            "canary": action.canary,
                        }),
                    )?;
                    format!("{id} declined")
                }
                other => return Err(format!("{id} is already {}", other.as_str()).into()),
            }
        }
        OwnerDecision::ApproveRelease { id, tree } => {
            approve_tree(ledger, "owner", id, tree, until, None, now)?;
            format!("{id} approved for {APPROVAL_HOURS} h")
        }
        OwnerDecision::DeclineRelease { id, tree } => {
            let release = load_release(ledger, id)?.ok_or_else(|| format!("{id} not found"))?;
            if release.tree != *tree {
                return Err(format!("{id} changed since it was shown").into());
            }
            match release.state.as_str() {
                "approved" => {
                    revoke_approval(ledger, "owner", id, tree, "revoked by owner")?;
                    format!("approval of {id} revoked")
                }
                "staged" => {
                    ledger.append(
                        "release.changed",
                        "owner",
                        json!({
                            "id": id,
                            "tree": tree,
                            "state": "refused",
                            "reason": "declined by owner",
                        }),
                    )?;
                    format!("{id} declined")
                }
                other => return Err(format!("{id} is already {other}").into()),
            }
        }
        OwnerDecision::Rate {
            set,
            pair,
            choice,
            use_kind,
            goal,
            seconds,
        } => {
            if !matches!(choice.as_str(), "a" | "b" | "tie") {
                return Err(format!("unknown choice '{choice}'").into());
            }
            let rated: bool = ledger.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM rating WHERE set_id = ?1 AND pair = ?2 AND use = ?3)",
                [set, pair, use_kind],
                |r| r.get(0),
            )?;
            if rated {
                return Err(format!("{pair} is already rated").into());
            }
            let mut data = json!({
                "set": set,
                "pair": pair,
                "choice": choice,
                "use": use_kind,
                "seconds": seconds,
            });
            if let Some(goal) = goal {
                data["goal"] = json!(goal);
            }
            ledger.append("rating.recorded", "owner", data)?;
            format!("{pair} rated")
        }
        OwnerDecision::StrategistEnabled { goal, enabled } => {
            set_strategist_enabled(ledger, goal, *enabled, "owner")?;
            format!("strategist {}", if *enabled { "on" } else { "off" })
        }
        OwnerDecision::StrategistMode { goal, mode } => {
            set_strategist_mode(ledger, goal, *mode, "owner")?;
            match mode {
                StrategistMode::Propose => "the strategist asks you first".to_string(),
                StrategistMode::File => "the strategist files questions itself".to_string(),
            }
        }
        OwnerDecision::SlotShare { slot, pct } => {
            let pct = pct.clamp(0.0, 100.0);
            set_slot_share_pct(ledger, slot, pct, "owner")?;
            format!("{slot} limited to {pct:.0} %")
        }
        OwnerDecision::SlotEnabled { slot, enabled } => {
            set_slot_enabled(ledger, slot, *enabled, "owner")?;
            format!("{slot} {}", if *enabled { "on" } else { "off" })
        }
        OwnerDecision::FleetMaxLegs { max } => {
            let mut fleet = load_fleet_config(ledger)?;
            fleet.max_total_legs = *max;
            set_fleet_config(ledger, &fleet, "owner")?;
            format!("up to {} legs at once", fleet.max_total_legs)
        }
        OwnerDecision::Say { text, instead_of } => {
            if text.trim().is_empty() {
                return Err("there is nothing to say".into());
            }
            if let Some(of) = instead_of.as_deref().filter(|of| *of != GOAL) {
                let is_it = |m: &Message| m.id == of && m.who == Who::Owner;
                if !messages(ledger)?.iter().any(is_it) {
                    return Err("That is no longer part of the talk.".into());
                }
            }
            let id = keeper::next_id(ledger, "n")?;
            let said = json!({"id": id, "who": "owner", "text": text, "instead_of": instead_of});
            ledger.append("message.said", "owner", said)?;
            format!("{id} said")
        }
        OwnerDecision::End => {
            close_charter(ledger, GOAL, CharterState::Ended, None, None, "owner")?;
            "the goal is ended".to_string()
        }
    })
}
