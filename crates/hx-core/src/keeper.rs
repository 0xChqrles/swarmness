//! The records of a goal that is worked on by one keeper and its workers
//! (`docs/spec/records.md`): what was said, the tasks, the kept versions of the project,
//! the sessions, the instruments that were put in use, their calls, and what they woke the keeper for.
//!
//! Each record is one row of the `state` table, made only from its events ([`row_key`]). A writer
//! may pass one of the structs below as the data of an event: the times are left out, because the
//! ledger stamps them, and a field that is `None` is written as `null` and clears the one before.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::charter::{load_charter, words_in, CharterState};
use crate::error::{HxCoreError, Result};
use crate::ledger::Ledger;

/// One home per goal, so the goal has the same id in every ledger.
pub const GOAL: &str = "g1";

/// The first version: the project as it was at the start. No task made it.
pub const START: &str = "t0";

/// The instrument whose service is the page of the owner.
pub const PAGE: &str = "page";

/// The most that a record holds of a worker's last words.
pub const SAID_MAX_BYTES: usize = 4096;
/// The most that a record holds of what a program printed or was given, of the words of a wake, and
/// of the keeper's line on where the goal stands (PROPOSED).
pub const LINE_MAX_CHARS: usize = 200;

/// The key of the last `status.said` in the `state` table.
pub(crate) const STATUS_ROW: &str = "status";
/// The key of the event with which the owner last started the goal. A view from before 2026-12-30 has
/// none: then the goal began with its first words.
pub(crate) const START_ROW: &str = "start";
/// How the keys begin of the events with which they opened it again, and of each start before one.
pub(crate) const TURN_ROW: &str = "turn:";

/// `goal.json` in the home of a goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalFile {
    pub project: PathBuf,
    /// The port of each instrument that has had a service: the owner keeps the link of the page.
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    Owner,
    Keeper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Keeper,
    Worker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Open,
    Running,
    Ended,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Started,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEnd {
    Ended,
    Limit,
    Throttle,
    SignedOut,
    Failed,
    Silent,
    Stopped,
    /// The owner stopped the keeper: it does not start again before they write.
    Interrupted,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentState {
    InUse,
    Dropped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub who: Who,
    pub text: String,
    /// The version that was put into the owner's project with these words.
    pub result: Option<String>,
    /// Where it is: a branch of the project, or a folder beside it when it has no git.
    pub branch: Option<String>,
    pub folder: Option<PathBuf>,
    /// The owner went back: this stands in place of their message with this id, or of the goal
    /// ([`GOAL`]), and what was said after that one is no longer part of the talk.
    #[serde(default)]
    pub instead_of: Option<String>,
    #[serde(skip_serializing)]
    pub at: DateTime<Utc>,
}

/// Where the goal stands, in one line of the keeper. hx shows it and does not read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Empty when the keeper took it away.
    pub text: String,
    #[serde(skip_serializing)]
    pub at: DateTime<Utc>,
}

/// The goal in the owner's present words, and what was said about it since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Talk {
    pub goal: String,
    /// The goal is being worked out, and nobody works. `goal` is how the talk began, or what was in
    /// force before the owner opened it again.
    pub is_draft: bool,
    /// When the owner last started the goal, if there was a talk before it. `None` in a draft.
    pub started_at: Option<DateTime<Utc>>,
    /// Each `/start` and `/goal` of the owner, in order. A start without a talk before it is none.
    pub turns: Vec<Turn>,
    /// The last of them, or the start without a talk: nobody goes back to before it.
    pub since: DateTime<Utc>,
    /// When the owner said it, if they have put it in other words since the start.
    pub goal_at: Option<DateTime<Utc>>,
    /// The same for the work before a `/goal`: when they said it, and the words.
    pub earlier_goals: Vec<(DateTime<Utc>, String)>,
    pub messages: Vec<Message>,
    /// From when to when the talk went a way that the owner has taken back.
    pub forgotten: Vec<(DateTime<Utc>, DateTime<Utc>)>,
}

/// The owner went from the talk about the goal to the work on it, or back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub at: DateTime<Utc>,
    pub to: TurnTo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnTo {
    /// `/start`
    Work,
    /// `/goal`: they work the goal out again. `goal` was in force until then, since the `/start` before.
    Talk {
        goal: String,
        /// The first call that was made for it, if others were made before.
        first_call: Option<String>,
        /// The last one. `None`: none was made for it.
        last_call: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub state: TaskState,
    pub text: String,
    /// The version that the work goes on from.
    pub from: String,
    pub model: Option<String>,
    /// The keeper gave it out without a word on the instruments.
    #[serde(default)]
    pub no_instrument: bool,
    /// The last words of its worker.
    pub said: Option<String>,
    pub why: Option<String>,
    #[serde(skip_serializing)]
    pub at: DateTime<Utc>,
}

/// One start of the `run` of an instrument. Without `end` it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    /// The name of the instrument, and the one of its sets that runs: a later one changes nothing.
    pub instrument: String,
    pub set: String,
    /// The task whose worker called it. `None`: the keeper did.
    pub task: Option<String>,
    /// The version that it was given a copy of.
    pub version: Option<String>,
    /// What it was given, as [`one_line`].
    pub args: String,
    /// The last line that it printed, as [`one_line`]. hx shows it and does not read it.
    pub line: Option<String>,
    pub end: Option<String>,
    #[serde(skip_serializing)]
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing)]
    pub ended_at: Option<DateTime<Utc>>,
}

/// The `end` of a call whose program ended well.
pub const ENDED: &str = "ended";
/// How the `end` begins of a call whose program did not.
pub const FAILED: &str = "failed";
/// How it begins when somebody stopped the call: they know.
pub const STOPPED: &str = "stopped: ";
/// How it begins when hx went away while the call ran.
pub const CUT_OFF: &str = "cut off: ";

impl Call {
    /// It has ended, and not because somebody said so.
    pub fn is_news(&self) -> bool {
        let end = self.end.as_deref();
        end.is_some_and(|end| !end.starts_with(STOPPED))
    }

    /// `bench of t3.2`
    pub fn what(&self) -> String {
        match &self.version {
            Some(version) => format!("{} of {version}", self.instrument),
            None => self.instrument.clone(),
        }
    }

    /// The one line that stands for its result.
    pub fn result(&self) -> String {
        let line = self.line.as_deref();
        match self.end.as_deref() {
            Some(ENDED) => line.unwrap_or("it printed nothing").to_string(),
            Some(end) => line.map_or(end.to_string(), |line| format!("{end}: {line}")),
            None => "is running".to_string(),
        }
    }
}

/// The last line of `text` with something in it, not longer than a record holds.
pub fn one_line(text: &str) -> Option<String> {
    let last = text.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    Some(last.chars().take(LINE_MAX_CHARS).collect())
}

/// A program of an instrument asked for the keeper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    pub id: String,
    pub instrument: String,
    /// The call that said it. `None`: the service did.
    pub call: Option<String>,
    pub text: String,
    #[serde(skip_serializing)]
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub task: String,
    pub from: Option<String>,
    pub commit: String,
    pub left_out: Vec<String>,
    #[serde(skip_serializing)]
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub role: Role,
    pub task: Option<String>,
    pub account: String,
    pub model: Option<String>,
    /// The one that the tool was given. An hx from before 2026-12-27 gave none when nobody named one.
    #[serde(default)]
    pub effort: Option<String>,
    /// Nobody named that effort: it is the one that hx gives then.
    #[serde(default)]
    pub is_usual_effort: bool,
    /// The model that answered, when the tool said it.
    #[serde(default)]
    pub answered: Option<String>,
    /// The one that should have, when `answered` is another.
    #[serde(default)]
    pub in_place_of: Option<String>,
    pub tool_version: String,
    /// What woke the keeper.
    pub why: Option<String>,
    pub state: SessionState,
    pub end: Option<SessionEnd>,
    /// The tool's own error.
    pub words: Option<String>,
    pub wake_at: Option<DateTime<Utc>>,
    /// Who the keeper is from its next session on, in its own words: `claude-2/NAME@high`.
    pub next_keeper: Option<String>,
    /// When a keeper said that. It is handed on together with it.
    #[serde(default)]
    pub named_at: Option<DateTime<Utc>>,
    /// The tasks, calls and wakes that this keeper has read about to the end, and in a draft the words
    /// of the owner: they are no news for the next one. Only on record when it [is whole](Self::is_whole).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
    #[serde(skip_serializing)]
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing)]
    pub ended_at: Option<DateTime<Utc>>,
}

impl Session {
    /// The effort that somebody asked for.
    pub fn asked_effort(&self) -> Option<&str> {
        self.effort.as_deref().filter(|_| !self.is_usual_effort)
    }

    /// It has dealt with all that it was told: it ended by itself, or was ended while it waited for the
    /// owner to write.
    pub fn is_whole(&self) -> bool {
        self.end == Some(SessionEnd::Ended) || !self.seen.is_empty()
    }
}

/// One entry of the history: an instrument was put in use as it was then, or taken out of use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instrument {
    pub id: String,
    pub name: String,
    pub state: InstrumentState,
    /// What it is, or why it is out of use.
    pub text: String,
    /// The task whose worker did it. `None`: the keeper did, or an hx from before 2026-12-27 did not
    /// say.
    #[serde(default)]
    pub task: Option<String>,
    #[serde(skip_serializing)]
    pub at: DateTime<Utc>,
}

/// Whether an instrument can have this name: it becomes a folder, and `look` takes ids too.
pub fn is_name(name: &str) -> bool {
    let letters = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    let is_id = |prefix| number(prefix, name).is_some();
    !name.is_empty()
        && !name.starts_with('-')
        && name.bytes().all(letters)
        && !["t", "n", "w", "o", "c", "k"].into_iter().any(is_id)
}

/// Refuses an event with a wrong writer, a missing field or an id of another shape. What passes
/// here can always be read back, so one bad event cannot close the ledger to its readers.
pub fn validate_keeper_event(event: &str, by: &str, data: &Value) -> Result<()> {
    for stamp in ["at", "started_at", "ended_at"] {
        if data.get(stamp).is_some() {
            return Err(refused(event, format!("the ledger stamps '{stamp}'")));
        }
    }
    let row = lay_over(None, event, data, "1970-01-01T00:00:00Z");
    match event {
        "message.said" => {
            let m: Message = read(event, row)?;
            is_id(event, "id", is_plain("n", &m.id))?;
            is_id(event, "result", m.result.iter().all(|v| is_version(v)))?;
            let by_owner = m.who == Who::Owner;
            let is_there = |of: &String| by_owner && (of == GOAL || is_plain("n", of));
            is_id(event, "instead_of", m.instead_of.iter().all(is_there))?;
            written_by(event, by, m.who == Who::Owner)
        }
        "status.said" => {
            let s: Status = read(event, row)?;
            is_short(event, "text", &s.text)?;
            written_by(event, by, false)
        }
        "task.changed" => {
            let t: Task = read(event, row)?;
            is_id(event, "id", is_plain("t", &t.id))?;
            is_id(event, "from", is_version(&t.from))?;
            if t.said.is_some_and(|s| s.len() > SAID_MAX_BYTES) {
                let words = format!("'said' is longer than {SAID_MAX_BYTES} bytes");
                return Err(refused(event, words));
            }
            written_by(event, by, false)
        }
        "version.kept" => {
            let v: Version = read(event, row)?;
            is_id(event, "id", is_version(&v.id))?;
            let of_task = number("t", &v.id).map(|(task, _)| format!("t{task}"));
            is_id(event, "task", of_task.as_ref() == Some(&v.task))?;
            is_id(event, "from", v.from.iter().all(|f| is_version(f)))?;
            written_by(event, by, false)
        }
        "session.changed" => {
            let s: Session = read(event, row)?;
            is_id(event, "id", is_plain("w", &s.id))?;
            is_id(event, "task", s.task.iter().all(|t| is_plain("t", t)))?;
            written_by(event, by, false)
        }
        "instrument.set" => {
            let o: Instrument = read(event, row)?;
            is_id(event, "id", is_plain("o", &o.id))?;
            is_id(event, "name", is_name(&o.name))?;
            is_id(event, "task", o.task.iter().all(|t| is_plain("t", t)))?;
            written_by(event, by, false)
        }
        "call.changed" => {
            let c: Call = read(event, row)?;
            is_id(event, "id", is_plain("c", &c.id))?;
            is_id(event, "instrument", is_name(&c.instrument))?;
            is_id(event, "set", is_plain("o", &c.set))?;
            is_id(event, "task", c.task.iter().all(|t| is_plain("t", t)))?;
            is_id(event, "version", c.version.iter().all(|v| is_version(v)))?;
            is_short(event, "args", &c.args)?;
            is_short(event, "line", c.line.as_deref().unwrap_or_default())?;
            written_by(event, by, false)
        }
        "keeper.woken" => {
            let k: Wake = read(event, row)?;
            is_id(event, "id", is_plain("k", &k.id))?;
            is_id(event, "instrument", is_name(&k.instrument))?;
            is_id(event, "call", k.call.iter().all(|c| is_plain("c", c)))?;
            is_short(event, "text", &k.text)?;
            written_by(event, by, false)
        }
        _ => Err(refused(event, "not an event of the keeper".to_string())),
    }
}

/// Where the row of a record stands in the `state` table.
pub(crate) fn row_key(event: &str, id: &str) -> String {
    format!("keeper:{event}:{id}")
}

/// The row of a record after one more event: its fields laid over the row that is there.
pub(crate) fn lay_over(row: Option<Value>, event: &str, data: &Value, ts: &str) -> Value {
    let mut row = match row {
        Some(Value::Object(fields)) => fields,
        _ => Map::new(),
    };
    row.extend(data.as_object().cloned().unwrap_or_default());
    row.insert("at".to_string(), ts.into());
    if matches!(event, "session.changed" | "call.changed") {
        let word = |field: &str| row.get(field).and_then(Value::as_str);
        let has_ended = match event {
            "session.changed" => word("state") == Some("ended"),
            _ => word("end").is_some(),
        };
        if has_ended {
            row.insert("ended_at".to_string(), ts.into());
        }
        // An end without a start still gets a start: a row without one could not be read.
        row.entry("started_at").or_insert_with(|| ts.into());
    }
    Value::Object(row)
}

/// The next free id of a task (`t`), message (`n`), session (`w`), set of an instrument (`o`), call
/// (`c`) or wake (`k`).
pub fn next_id(l: &Ledger, prefix: &str) -> Result<String> {
    let event = match prefix {
        "t" => "task.changed",
        "n" => "message.said",
        "w" => "session.changed",
        "o" => "instrument.set",
        "c" => "call.changed",
        "k" => "keeper.woken",
        _ => return Err(refused("next_id", format!("no record has ids '{prefix}'"))),
    };
    let last = numbered_rows(l, event, prefix)?.pop();
    let next = last.map_or(1, |((n, _), _)| n + 1);
    Ok(format!("{prefix}{next}"))
}

/// The talk as it is now, without what the owner went back before.
pub fn talk(l: &Ledger) -> Result<Talk> {
    let (state, goal) = load_charter(l, GOAL)?;
    let course = Course::of(l)?;
    let mut talk = follow(goal, said(l)?, &course, DateTime::UNIX_EPOCH).0;
    let first = talk.messages.first();
    let first_at = first.map(|m| m.at);
    talk.is_draft = state == CharterState::Draft;
    talk.turns = course.turns(l, first_at)?;
    let last = talk.turns.last().filter(|_| !talk.is_draft);
    talk.started_at = last.map(|turn| turn.at);
    if let Some(first) = first.filter(|_| talk.is_draft && !course.has_begun()) {
        talk.goal = first.text.clone();
    }
    Ok(talk)
}

pub fn messages(l: &Ledger) -> Result<Vec<Message>> {
    let course = Course::of(l)?;
    let all = follow(String::new(), said(l)?, &course, DateTime::UNIX_EPOCH);
    Ok(all.0.messages)
}

fn said(l: &Ledger) -> Result<Vec<Message>> {
    records(l, "message.said", "n")
}

/// When the owner started the goal and when they opened it again: between two of these it was worked
/// on, or worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Course {
    /// Each with whether the work began then, and with the blob that it names.
    turns: Vec<(DateTime<Utc>, bool, Option<String>)>,
    /// Whether it began with the work: it was started before that was kept apart.
    began_with_work: bool,
}

impl Course {
    pub fn of(l: &Ledger) -> Result<Self> {
        let ask = "SELECT DISTINCT since, value FROM state WHERE key = ?1 OR key LIKE ?2 || '%'";
        let mut ask = l.connection().prepare(ask)?;
        let mut rows = ask.query([START_ROW, TURN_ROW])?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next()? {
            let at = DateTime::parse_from_rfc3339(&row.get::<_, String>(0)?);
            let at = at.map_err(|e| refused("charter.changed", e.to_string()))?;
            let value: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
            let word = |field: &str| value.get(field).and_then(Value::as_str);
            let is_start = word("state") == Some(CharterState::Active.as_str());
            turns.push((
                at.with_timezone(&Utc),
                is_start,
                word("charter").map(String::from),
            ));
        }
        turns.sort();
        let began_with_work = match turns.first() {
            Some((_, is_start, _)) => !is_start,
            None => !is_draft(l)?,
        };
        Ok(Self {
            turns,
            began_with_work,
        })
    }

    /// Whether the work has ever begun, by an event that is kept apart.
    pub fn has_begun(&self) -> bool {
        !self.turns.is_empty()
    }

    /// When the present talk, or the present work, began.
    pub fn since(&self) -> DateTime<Utc> {
        self.since_of(DateTime::<Utc>::MAX_UTC)
    }

    /// The same for the talk or the work that went on at that time.
    pub fn since_of(&self, at: DateTime<Utc>) -> DateTime<Utc> {
        let last = self.last_before(at);
        last.map_or(DateTime::UNIX_EPOCH, |(began, ..)| *began)
    }

    /// When the work first began.
    pub fn first_start(&self) -> DateTime<Utc> {
        let mut starts = self.turns.iter().filter(|(_, is_start, _)| *is_start);
        let first = starts.next().filter(|_| !self.began_with_work);
        first.map_or(DateTime::UNIX_EPOCH, |(at, ..)| *at)
    }

    /// When the owner last opened the goal again.
    pub fn reopened_at(&self) -> Option<DateTime<Utc>> {
        let mut last = self.turns.iter().rev();
        last.find(|(_, is_start, _)| !is_start).map(|(at, ..)| *at)
    }

    /// Whether the goal was worked on at that time, and not worked out.
    pub fn is_work(&self, at: DateTime<Utc>) -> bool {
        let last = self.last_before(at);
        last.map_or(self.began_with_work, |(_, is_start, _)| *is_start)
    }

    fn last_before(&self, at: DateTime<Utc>) -> Option<&(DateTime<Utc>, bool, Option<String>)> {
        self.turns
            .iter()
            .take_while(|(began, ..)| *began <= at)
            .last()
    }

    /// `first` is when the first words of the talk were said.
    fn turns(&self, l: &Ledger, first: Option<DateTime<Utc>>) -> Result<Vec<Turn>> {
        let calls = match self.reopened_at() {
            Some(_) => calls(l)?,
            None => Vec::new(),
        };
        let (mut turns, mut before) = (Vec::new(), 0);
        for (at, is_start, blob) in &self.turns {
            let until = calls.iter().take_while(|c| c.started_at < *at).count();
            let its = &calls[before..until];
            let first = its.first().filter(|_| before > 0);
            let to = match blob {
                Some(blob) if !is_start => TurnTo::Talk {
                    goal: words_in(l, blob)?,
                    first_call: first.map(|c| c.id.clone()),
                    last_call: its.last().map(|c| c.id.clone()),
                },
                _ => TurnTo::Work,
            };
            before = until;
            turns.push(Turn { at: *at, to });
        }
        let is_first = |turn: &Turn| turn.to == TurnTo::Work && first.is_none_or(|m| m >= turn.at);
        if turns.first().is_some_and(is_first) {
            turns.remove(0);
        }
        Ok(turns)
    }
}

/// Whether the goal is still being worked out: nothing is built before the owner starts it.
pub fn is_draft(l: &Ledger) -> Result<bool> {
    let ask = "SELECT state = 'draft' FROM goal WHERE id = ?1";
    let row = l.connection().query_row(ask, [GOAL], |r| r.get(0));
    Ok(row.optional()?.unwrap_or(false))
}

/// What the keeper said last about where the goal stands. It is no part of the talk, so it stays when
/// the owner goes back. It goes when they start another goal: it was about the work on the one before.
pub fn status(l: &Ledger) -> Result<Option<Status>> {
    let ask = "SELECT value FROM state WHERE key = ?1";
    let row = l
        .connection()
        .query_row(ask, [STATUS_ROW], |r| r.get::<_, String>(0));
    let last: Option<Status> = match row.optional()? {
        Some(raw) => serde_json::from_str(&raw)?,
        None => None,
    };
    let Some(last) = last.filter(|s| !s.text.is_empty()) else {
        return Ok(None);
    };
    let mut turns = Course::of(l)?.turns(l, None)?;
    turns.retain(|turn| turn.at > last.at);
    for turn in turns {
        if let TurnTo::Talk { goal, .. } = turn.to {
            if goal.trim() != load_charter(l, GOAL)?.1.trim() {
                return Ok(None);
            }
        }
    }
    Ok(Some(last))
}

/// The words that the owner went back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct WentBack {
    /// When they were said.
    pub at: DateTime<Utc>,
    /// They stood in place of others already: a keeper at work at that moment never heard them.
    pub is_reworded: bool,
}

/// To where the owner went back after `since`, the earliest point if they did so more than once.
/// `None`: they did not.
pub fn went_back(l: &Ledger, since: DateTime<Utc>) -> Result<Option<WentBack>> {
    Ok(follow(String::new(), said(l)?, &Course::of(l)?, since).1)
}

/// What was said before a `/start` or a `/goal` stays: nobody goes back to before it.
fn follow(
    goal: String,
    said: Vec<Message>,
    course: &Course,
    since: DateTime<Utc>,
) -> (Talk, Option<WentBack>) {
    let mut start = DateTime::UNIX_EPOCH;
    let mut reworded: Option<(DateTime<Utc>, String)> = None;
    let mut talk = Talk {
        goal,
        is_draft: false,
        started_at: None,
        turns: Vec::new(),
        since: course.since(),
        goal_at: None,
        earlier_goals: Vec::new(),
        messages: Vec::new(),
        forgotten: Vec::new(),
    };
    let mut back: Option<WentBack> = None;
    for m in said {
        // The words of an earlier start are on record with what came after it.
        if start != course.since_of(m.at) {
            start = course.since_of(m.at);
            talk.earlier_goals.extend(reworded.take());
        }
        let to = match m.instead_of.as_deref() {
            Some(GOAL) => {
                let at = reworded.as_ref().map_or(start, |(at, _)| *at);
                let is_reworded = reworded.is_some();
                let before = talk.messages.iter().take_while(|m| m.at < start);
                Some((before.count(), WentBack { at, is_reworded }))
            }
            Some(id) => {
                let place = talk.messages.iter().position(|o| o.id == id);
                place.map(|place| {
                    let there = &talk.messages[place];
                    let (at, is_reworded) = (there.at, there.instead_of.is_some());
                    (place, WentBack { at, is_reworded })
                })
            }
            None => None,
        };
        if let Some((keep, to)) = to {
            talk.messages.truncate(keep);
            talk.forgotten.push((to.at, m.at));
            if m.at > since {
                back = Some(back.map_or(to, |b| b.min(to)));
            }
        }
        if m.instead_of.as_deref() == Some(GOAL) {
            reworded = Some((m.at, m.text));
        } else {
            talk.messages.push(m);
        }
    }
    match reworded {
        Some((at, goal)) if start == talk.since => (talk.goal, talk.goal_at) = (goal, Some(at)),
        reworded => talk.earlier_goals.extend(reworded),
    }
    (talk, back)
}

pub fn tasks(l: &Ledger) -> Result<Vec<Task>> {
    records(l, "task.changed", "t")
}

pub fn versions(l: &Ledger) -> Result<Vec<Version>> {
    records(l, "version.kept", "t")
}

pub fn sessions(l: &Ledger) -> Result<Vec<Session>> {
    records(l, "session.changed", "w")
}

/// The history of all instruments, the newest last.
pub fn instruments(l: &Ledger) -> Result<Vec<Instrument>> {
    records(l, "instrument.set", "o")
}

/// The newest set of each name, unless it was taken out of use. In the order of their names.
pub fn instruments_in_use(l: &Ledger) -> Result<Vec<Instrument>> {
    Ok(in_use(&instruments(l)?).into_iter().cloned().collect())
}

/// The same from a history that was read already.
pub fn in_use(history: &[Instrument]) -> Vec<&Instrument> {
    let newest: BTreeMap<&str, &Instrument> =
        history.iter().map(|o| (o.name.as_str(), o)).collect();
    let mut sets: Vec<&Instrument> = newest.into_values().collect();
    sets.retain(|o| o.state == InstrumentState::InUse);
    sets
}

pub fn calls(l: &Ledger) -> Result<Vec<Call>> {
    records(l, "call.changed", "c")
}

pub fn wakes(l: &Ledger) -> Result<Vec<Wake>> {
    records(l, "keeper.woken", "k")
}

/// The records that `event` writes, in the order of their number.
fn records<T: DeserializeOwned>(l: &Ledger, event: &str, prefix: &str) -> Result<Vec<T>> {
    numbered_rows(l, event, prefix)?
        .into_iter()
        .map(|(_, row)| Ok(serde_json::from_value(row)?))
        .collect()
}

fn numbered_rows(l: &Ledger, event: &str, prefix: &str) -> Result<Vec<((u64, u64), Value)>> {
    let mut stmt = l
        .connection()
        .prepare("SELECT value FROM state WHERE key LIKE ?1")?;
    let mut rows = Vec::new();
    for raw in stmt.query_map([row_key(event, "%")], |r| r.get::<_, String>(0))? {
        let row: Value = serde_json::from_str(&raw?)?;
        let id = row.get("id").and_then(Value::as_str);
        if let Some(n) = id.and_then(|id| number(prefix, id)) {
            rows.push((n, row));
        }
    }
    rows.sort_by_key(|(n, _)| *n);
    Ok(rows)
}

/// `t3` is (3, 0) and `t3.2` is (3, 2). Only the one plain spelling of an id counts: ids become
/// names of folders and of git tags.
fn number(prefix: &str, id: &str) -> Option<(u64, u64)> {
    let digits = id.strip_prefix(prefix)?;
    let (n, k) = digits.split_once('.').unwrap_or((digits, "0"));
    let (n, k): (u64, u64) = (n.parse().ok()?, k.parse().ok()?);
    let plain = match k {
        0 => format!("{prefix}{n}"),
        _ => format!("{prefix}{n}.{k}"),
    };
    (plain == id).then_some((n, k))
}

fn is_plain(prefix: &str, id: &str) -> bool {
    number(prefix, id).is_some_and(|(_, k)| k == 0)
}

fn is_version(id: &str) -> bool {
    id == START || number("t", id).is_some_and(|(_, k)| k > 0)
}

fn read<T: DeserializeOwned>(event: &str, row: Value) -> Result<T> {
    serde_json::from_value(row).map_err(|e| refused(event, e.to_string()))
}

fn is_id(event: &str, field: &str, ok: bool) -> Result<()> {
    if ok {
        return Ok(());
    }
    Err(refused(
        event,
        format!("'{field}' is not an id it can have"),
    ))
}

fn is_short(event: &str, field: &str, text: &str) -> Result<()> {
    if text.chars().count() <= LINE_MAX_CHARS {
        return Ok(());
    }
    Err(refused(
        event,
        format!("'{field}' is longer than {LINE_MAX_CHARS} characters"),
    ))
}

fn written_by(event: &str, by: &str, is_owners: bool) -> Result<()> {
    let writer = if is_owners { "owner" } else { "runner" };
    if by == writer {
        return Ok(());
    }
    Err(HxCoreError::Epistemic(format!(
        "this {event} is written by '{writer}', got by='{by}'"
    )))
}

fn refused(event: &str, message: String) -> HxCoreError {
    HxCoreError::InvalidEvent {
        event_type: event.to_string(),
        message,
    }
}
