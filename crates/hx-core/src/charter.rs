//! The goal in the owner's words, and whether it is still open. The words are a small TOML file
//! among the blobs of the ledger; a goal from before 2026-12-27 may have more in it.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{HxCoreError, Result};
use crate::ledger::Ledger;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharterState {
    Draft,
    Active,
    Done,
    Ended,
    Stopped,
}

impl CharterState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Done => "done",
            Self::Ended => "ended",
            Self::Stopped => "stopped",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "draft" => Ok(Self::Draft),
            "active" => Ok(Self::Active),
            "done" => Ok(Self::Done),
            "ended" => Ok(Self::Ended),
            "stopped" => Ok(Self::Stopped),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid charter state '{other}'"
            ))),
        }
    }

    /// Valid transitions: `draft -> active | stopped`, `active -> done | ended | stopped`.
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Draft, Self::Active | Self::Stopped)
                | (Self::Active, Self::Done | Self::Ended | Self::Stopped)
        )
    }
}

#[derive(Serialize, Deserialize)]
struct Charter {
    goal: Goal,
}

#[derive(Serialize, Deserialize)]
struct Goal {
    statement: String,
}

/// Records a new goal. It is a draft until `charter.changed` makes it active.
pub fn record_charter(ledger: &mut Ledger, id: &str, statement: &str) -> Result<()> {
    if statement.trim().is_empty() {
        return Err(HxCoreError::Epistemic("a goal needs words".to_string()));
    }
    let statement = statement.to_string();
    let charter = toml::to_string(&Charter {
        goal: Goal { statement },
    });
    let charter = charter.map_err(|e| HxCoreError::Epistemic(e.to_string()))?;
    let blob = ledger.store_blob(charter.as_bytes())?;
    let state = CharterState::Draft.as_str();
    let data = json!({"id": id, "charter": blob, "state": state});
    ledger.append("charter.recorded", "owner", data).map(|_| ())
}

/// The state of a goal, and what the owner said that they want.
pub fn load_charter(ledger: &Ledger, id: &str) -> Result<(CharterState, String)> {
    let row: Option<(String, String)> = ledger
        .connection()
        .query_row("SELECT state, charter FROM goal WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let (state, blob) = row.ok_or_else(|| HxCoreError::NotFound(format!("goal '{id}'")))?;
    let text = String::from_utf8(ledger.read_blob(&blob)?);
    let text = text.map_err(|e| HxCoreError::BlobIntegrity {
        hash: blob,
        message: format!("the charter is no text: {e}"),
    })?;
    let charter: Charter = toml::from_str(&text)?;
    Ok((CharterState::parse(&state)?, charter.goal.statement))
}

/// Whether the goal is there and not over.
pub fn is_open(ledger: &Ledger, id: &str) -> Result<bool> {
    let ask = "SELECT state IN ('draft', 'active') FROM goal WHERE id = ?1";
    let row = ledger.connection().query_row(ask, [id], |r| r.get(0));
    Ok(row.optional()?.unwrap_or(false))
}

/// Ends a goal. Only the owner does.
pub fn close_charter(ledger: &mut Ledger, id: &str, state: CharterState) -> Result<()> {
    let data = json!({"id": id, "state": state.as_str()});
    ledger.append("charter.changed", "owner", data).map(|_| ())
}
