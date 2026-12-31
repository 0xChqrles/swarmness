//! How the owner's window speaks to a goal (`docs/spec/processes.md`). A running engine
//! is asked through files: `control/outbox/<id>.json`, answered in `control/inbox/<id>.json`, so
//! that the ledger has one writer. Without an engine the same code runs here, under its lock.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
use hx_core::keeper::{self, is_draft, messages, Course, Message, Who, GOAL};
use hx_core::{close_charter, is_open, sha256_hex, CharterState, Ledger};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::common::{atomic_write_bytes, BenchError, Result};
use crate::engine::EngineLock;
use crate::goal::{reopen, start_draft};
use crate::keeper_loop::remove;
use crate::records::is_engine_running;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum OwnerCommand {
    /// Ends every session, call and service. The goal waits.
    Stop,
    /// Lets what is at work end by itself and starts nothing new. Then the goal stops.
    Finish,
    /// Goes on after [`OwnerCommand::Stop`] or [`OwnerCommand::Finish`].
    Resume,
    /// Stops the keeper of a goal, and nothing else, until the owner writes.
    Interrupt,
    Decide {
        decision: OwnerDecision,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum OwnerDecision {
    /// The owner writes to the keeper.
    Say {
        text: String,
        /// The owner goes back: this stands in place of their message with this id, or of the goal.
        #[serde(default)]
        instead_of: Option<String>,
    },
    /// The owner starts the work on a draft.
    Start {
        /// The goal as they saw it.
        goal: String,
        /// What they say with it.
        #[serde(default)]
        text: Option<String>,
    },
    /// The owner works the goal out again. The agents stop, and all that was made and measured stays.
    Goal {
        /// What they say with it. Without words nobody is asked: it is their turn.
        #[serde(default)]
        text: Option<String>,
    },
    /// Ends the goal. Only the owner does.
    End,
}

/// `control/outbox/<id>.json`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ControlRequest {
    v: u32,
    id: String,
    pub(crate) command: OwnerCommand,
    /// When the owner stops waiting. `None` never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<DateTime<Utc>>,
}

/// `control/inbox/<id>.json`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlResponse {
    v: u32,
    id: String,
    pub ok: bool,
    pub message: String,
}

pub type Answer = std::result::Result<String, String>;

impl ControlResponse {
    fn new(id: &str, answer: Answer) -> Self {
        Self {
            v: 1,
            id: id.to_string(),
            ok: answer.is_ok(),
            message: answer.unwrap_or_else(|refusal| refusal),
        }
    }
}

/// How long an owner who gave up still waits for the answer to a request already taken up.
const TAKEN_UP_WAIT: StdDuration = StdDuration::from_secs(5);
/// The same for a start: the project is copied meanwhile, and one can be large. PROPOSED.
const COPY_WAIT: StdDuration = StdDuration::from_secs(10 * 60);

/// The answer to a request that an engine does not understand.
const NOT_READ: &str = "the request could not be read: nothing was recorded";
/// The same for the owner: this program wrote it, so the engine is an older one.
const OLDER_ENGINE: &str =
    "This goal still runs with hx from before the update, which does not know this yet. Once it was \
     stopped and goes on, it does.";

/// Has a command of the owner carried out. `Stop` writes the file `STOP` first, so it holds even
/// when the engine cannot be reached. Without an answer within `timeout` the request is withdrawn,
/// unless it is `Stop`, and the error is [`BenchError::SupervisorSilent`]; when it was already
/// taken up it is [`BenchError::ResultUnknown`].
pub fn send_owner_command(
    home: &Path,
    command: OwnerCommand,
    timeout: StdDuration,
) -> Result<ControlResponse> {
    if matches!(command, OwnerCommand::Stop) {
        write_stop_file(home)?;
    }
    if is_engine_running(home) {
        let mut answer = ask_engine(home, command, timeout)?;
        if !answer.ok && answer.message == NOT_READ {
            answer.message = OLDER_ENGINE.to_string();
        }
        return Ok(answer);
    }
    let _lock = EngineLock::acquire(home)?;
    let mut ledger = Ledger::open(home)?;
    let answer = apply(home, &mut ledger, &command)?;
    Ok(ControlResponse::new(&new_id(), answer))
}

fn ask_engine(home: &Path, command: OwnerCommand, timeout: StdDuration) -> Result<ControlResponse> {
    let id = new_id();
    let request_path = home.join("control/outbox").join(format!("{id}.json"));
    let answer_path = home.join("control/inbox").join(format!("{id}.json"));
    let is_stop = matches!(command, OwnerCommand::Stop);
    let taken_up_wait = if is_start(&command) {
        COPY_WAIT
    } else {
        TAKEN_UP_WAIT
    };
    let end = Duration::from_std(timeout).ok();
    let end = end.and_then(|wait| Utc::now().checked_add_signed(wait));
    let request = ControlRequest {
        v: 1,
        id,
        command,
        expires_at: end.filter(|_| !is_stop),
    };
    atomic_write_bytes(&request_path, &serde_json::to_vec(&request)?)?;

    if let Some(answer) = wait_for_answer(&answer_path, timeout) {
        return Ok(answer);
    }
    let silence = if is_stop {
        "nothing new starts, but the engine has not answered: what runs may not have ended yet"
    } else if withdraw(&request_path) {
        "the engine did not answer: nothing was recorded"
    } else if let Some(answer) = wait_for_answer(&answer_path, taken_up_wait) {
        return Ok(answer);
    } else {
        let unknown = "the engine took this up and has not answered: its result is not known yet";
        return Err(BenchError::ResultUnknown(unknown.to_string()));
    };
    Err(BenchError::SupervisorSilent(silence.to_string()))
}

fn is_start(command: &OwnerCommand) -> bool {
    let start = |decision: &OwnerDecision| matches!(decision, OwnerDecision::Start { .. });
    matches!(command, OwnerCommand::Decide { decision } if start(decision))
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

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    sha256_hex(format!("{}:{nanos}:{n}", std::process::id()).as_bytes())[..8].to_string()
}

/// In the home of a goal while what is at work ends by itself, before the goal stops.
pub const FINISH: &str = "FINISH";

pub(crate) fn write_stop_file(home: &Path) -> Result<()> {
    atomic_write_bytes(&home.join("STOP"), b"stop\n")
}

/// Writes one command to the ledger. A refusal is an answer, never an error: the engine must not
/// end because an owner asked for something twice.
pub(crate) fn apply(home: &Path, ledger: &mut Ledger, command: &OwnerCommand) -> Result<Answer> {
    let done = match command {
        OwnerCommand::Decide { decision } => {
            let answer = apply_owner_decision(ledger, decision);
            // What the owner starts goes on, also when it was stopped before. So does a talk.
            let goes_on = is_start(command) || matches!(decision, OwnerDecision::Goal { .. });
            let is_held = || ["STOP", FINISH].iter().any(|file| home.join(file).exists());
            if answer.is_ok() && goes_on && is_held() {
                go_on(home, ledger)?;
            }
            return Ok(answer);
        }
        // Only an engine has a keeper at work, and it does this itself.
        OwnerCommand::Interrupt => "the keeper is not at work",
        OwnerCommand::Stop => {
            record_stop(ledger, true)?;
            "stopped"
        }
        // An engine does this itself. Without one nothing is at work.
        OwnerCommand::Finish => {
            write_stop_file(home)?;
            record_stop(ledger, true)?;
            "stopped"
        }
        OwnerCommand::Resume => {
            go_on(home, ledger)?;
            "goes on"
        }
    };
    Ok(Ok(done.to_string()))
}

fn go_on(home: &Path, ledger: &mut Ledger) -> Result<()> {
    for file in ["STOP", FINISH] {
        remove(&home.join(file))?;
    }
    record_stop(ledger, false)
}

pub(crate) fn record_stop(ledger: &mut Ledger, is_stopped: bool) -> Result<()> {
    let stop = json!({"control": "stop", "active": is_stopped});
    ledger.append("control.changed", "owner", stop)?;
    Ok(())
}

/// Applies one decision as the owner. `Err` carries the reason of a refusal, in words.
pub fn apply_owner_decision(ledger: &mut Ledger, decision: &OwnerDecision) -> Answer {
    decide(ledger, decision).map_err(|e| e.to_string())
}

fn decide(
    ledger: &mut Ledger,
    decision: &OwnerDecision,
) -> std::result::Result<String, Box<dyn std::error::Error>> {
    match decision {
        OwnerDecision::Say { text, instead_of } => {
            if text.trim().is_empty() {
                return Err("there is nothing to say".into());
            }
            if let Some(of) = instead_of.as_deref() {
                // A draft begins with a message, and nobody goes back to before a `/start` or a `/goal`.
                let since = Course::of(ledger)?.since();
                let is_it = |m: &Message| m.id == of && m.who == Who::Owner && m.at >= since;
                let is_there = match of {
                    GOAL => !is_draft(ledger)?,
                    _ => messages(ledger)?.iter().any(is_it),
                };
                if !is_there {
                    return Err("That is no longer part of the talk.".into());
                }
            }
            let id = keeper::next_id(ledger, "n")?;
            let said = json!({"id": id, "who": "owner", "text": text, "instead_of": instead_of});
            ledger.append("message.said", "owner", said)?;
            Ok(format!("{id} said"))
        }
        OwnerDecision::Start { goal, text } => {
            if !is_draft(ledger)? {
                return Err("The work has already begun.".into());
            }
            start_draft(ledger, goal, |ledger| match text.clone() {
                Some(text) => {
                    let instead_of = None;
                    decide(ledger, &OwnerDecision::Say { text, instead_of }).map(|_| ())
                }
                None => Ok(()),
            })?;
            Ok("the work begins".to_string())
        }
        OwnerDecision::Goal { text } => {
            if !is_open(ledger, GOAL)? {
                return Err("This goal is over.".into());
            }
            if is_draft(ledger)? {
                return Err("We are already working out the goal.".into());
            }
            reopen(ledger)?;
            if let Some(text) = text.clone().filter(|text| !text.trim().is_empty()) {
                let instead_of = None;
                decide(ledger, &OwnerDecision::Say { text, instead_of })?;
            }
            Ok("the goal is open again".to_string())
        }
        OwnerDecision::End => {
            close_charter(ledger, GOAL, CharterState::Ended)?;
            Ok("the goal is ended".to_string())
        }
    }
}

// --- the side of the engine ----------------------------------------------------------------------

/// The files in the outbox with this extension, in order, each with its id.
fn control_files(home: &Path, extension: &str) -> Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(home.join("control/outbox"))? {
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

fn answer_control(home: &Path, id: &str, taken: &Path, answer: Answer) -> Result<()> {
    let answer = serde_json::to_vec(&ControlResponse::new(id, answer))?;
    let place = home.join("control/inbox").join(format!("{id}.json"));
    atomic_write_bytes(&place, &answer)?;
    let _ = fs::remove_file(taken);
    Ok(())
}

/// A request that an earlier engine took up and did not answer is never applied again.
pub(crate) fn give_up_taken_requests(home: &Path) -> Result<()> {
    for (id, taken) in control_files(home, "taken")? {
        let unknown = "the engine ended while it held this request: its result is not known";
        answer_control(home, &id, &taken, Err(unknown.to_string()))?;
    }
    Ok(())
}

/// Takes every request that waits, and answers each with what `carry_out` says.
pub(crate) fn answer_requests(
    home: &Path,
    mut carry_out: impl FnMut(&OwnerCommand) -> Result<Answer>,
) -> Result<()> {
    for (id, path) in control_files(home, "json")? {
        // One rename decides between this engine and an owner who withdraws.
        let taken = path.with_extension("taken");
        if fs::rename(&path, &taken).is_err() {
            continue;
        }
        let request = fs::read(&taken).ok();
        let request: Option<ControlRequest> =
            request.and_then(|raw| serde_json::from_slice(&raw).ok());
        let answer = match request {
            None => Err(NOT_READ.to_string()),
            Some(r) if r.expires_at.is_some_and(|end| Utc::now() > end) => {
                Err("asked too long ago: nothing was recorded".to_string())
            }
            Some(r) => carry_out(&r.command)?,
        };
        answer_control(home, &id, &taken, answer)?;
    }
    Ok(())
}
