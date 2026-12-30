//! The talk with the keeper, and what it and the workers do, as lines.
//!
//! What a session does is read from the raw stream of its tool, which hx keeps for each of them.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeDelta, Utc};
use hx_adapters::accounts::{BILLED, NO_NUMBER, STOPPED_EARLY, VENDORS};
use hx_adapters::activity::{Activity, Changed, Step, StepState, Tokens, What};
use hx_adapters::stream::{Lines, Retry};
use hx_adapters::ProviderKind;
use hx_bench::ask::clock;
use hx_bench::goal::keeper_folder;
use hx_bench::keeper_loop::{note_who_answered, GOAL_FILE};
use hx_core::keeper::{Instrument, Message, Role, Session, SessionEnd, SessionState, Task, Who};
use hx_core::keeper::{TaskState, Turn, TurnTo, GOAL};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::data::View;
use super::prose::prose;
use super::screens::{first_line, tone_of_id, what_was_set};
use super::{GOAL_WORD, START_WORD};
use crate::kit::ink;
use crate::text::{clean, count, cut, fold, wrap};
use crate::theme;

/// Of how many sessions of the keeper the talk shows what they did, the last ones. Of those before
/// them it has only what was said.
const SESSIONS: usize = 5;
/// The same for a task that is looked at.
const SESSIONS_OF_TASK: usize = 3;
/// The most that is shown at once of what a step printed, of a command and of a change.
const OUTPUT_LINES: usize = 3;
const FAILED_LINES: usize = 6;
const COMMAND_LINES: usize = 3;
const CHANGE_LINES: usize = 12;

const TEXT: Color = theme::INK;

// --- what the keeper does ------------------------------------------------------------------------

/// The raw streams of the sessions that are in sight, read as they grow.
#[derive(Default)]
pub struct Streams {
    home: Option<PathBuf>,
    open: BTreeMap<String, Stream>,
}

struct Stream {
    lines: Lines,
    activity: Activity,
    /// When each step was first seen. `None`: it was there before we looked.
    seen: Vec<Option<DateTime<Utc>>>,
    /// When we looked first.
    since: Option<DateTime<Utc>>,
    is_whole: bool,
}

impl Streams {
    /// Reads what is new: of the last keepers, of the workers at work and of the task in front.
    pub fn look(&mut self, v: &View, task: Option<&str>, now: DateTime<Utc>) {
        if self.home != v.home {
            (self.home, self.open) = (v.home.clone(), BTreeMap::new());
        }
        let Some(home) = &self.home else { return };
        let keepers: Vec<&Session> = keepers(v).collect();
        let its: Vec<&Session> = match task {
            Some(task) => sessions_of(v, task).collect(),
            None => Vec::new(),
        };
        let live = |s: &&Session| s.role == Role::Worker && s.state == SessionState::Started;
        let mut wanted = keepers[keepers.len().saturating_sub(SESSIONS)..].to_vec();
        wanted.extend(&its[its.len().saturating_sub(SESSIONS_OF_TASK)..]);
        wanted.extend(v.sessions.iter().filter(live));
        self.open.retain(|id, _| wanted.iter().any(|s| s.id == *id));
        for session in wanted {
            let stream = self
                .open
                .entry(session.id.clone())
                .or_insert_with(|| Stream {
                    lines: Lines::default(),
                    activity: Activity::new(vendor_of(&session.account)),
                    seen: Vec::new(),
                    since: None,
                    is_whole: false,
                });
            if !stream.is_whole {
                let folder = home.join("sessions").join(&session.id);
                let Stream {
                    lines, activity, ..
                } = stream;
                lines.read(&folder.join("raw/stdout.jsonl"), |line| activity.take(line));
                let at = stream.since.map(|_| now);
                stream.seen.resize(stream.activity.steps.len(), at);
                stream.since.get_or_insert(now);
                stream.is_whole = session.state == SessionState::Ended;
            }
        }
    }

    pub(super) fn of(&self, session: &Session) -> Option<&Activity> {
        self.open.get(&session.id).map(|s| &s.activity)
    }

    fn since(&self, session: &Session) -> Option<DateTime<Utc>> {
        self.open.get(&session.id)?.since
    }

    fn seen(&self, session: &Session, step: usize) -> Option<DateTime<Utc>> {
        *self.open.get(&session.id)?.seen.get(step)?
    }
}

fn keepers(v: &View) -> impl Iterator<Item = &Session> {
    v.sessions.iter().filter(|s| s.role == Role::Keeper)
}

fn sessions_of<'a>(v: &'a View, task: &'a str) -> impl Iterator<Item = &'a Session> {
    let its = move |s: &&Session| s.task.as_deref() == Some(task);
    v.sessions.iter().filter(its)
}

fn vendor_of(account: &str) -> ProviderKind {
    let tool = account.split('-').next();
    let vendor = VENDORS.into_iter().find(|v| Some(v.as_str()) == tool);
    vendor.unwrap_or(ProviderKind::Claude)
}

// --- the talk ------------------------------------------------------------------------------------

/// One thing in the talk.
pub(super) struct Entry<'a> {
    pub id: String,
    /// It still goes on.
    pub is_now: bool,
    what: Thing<'a>,
}

impl Entry<'_> {
    /// Whether this is what the owner said there: the id of a message, or [`GOAL`].
    pub fn is(&self, of: &str) -> bool {
        self.id.split(' ').next() == Some(of)
    }

    /// Tells its lines from those that it had before.
    pub fn key(&self) -> String {
        match &self.what {
            Thing::Work(all, _) => {
                let last = all.last().map_or("", |e| &e.id);
                format!("{} and {} to {last}", self.id, all.len())
            }
            _ => self.id.clone(),
        }
    }

    /// The ids of what is folded into it.
    pub fn holds(&self) -> Vec<String> {
        match &self.what {
            Thing::Work(all, _) => all.iter().map(|e| e.id.clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// One line in all: several of them stand together.
    pub fn is_short(&self) -> bool {
        matches!(self.what, Thing::Instrument(_))
    }
}

enum Thing<'a> {
    /// What the owner wants, or the keeper wants from a worker.
    Goal(&'a str),
    /// The owner went from the talk about the goal to the work on it, or back. With whether the work
    /// had begun before.
    Turn(&'a TurnTo, bool),
    Said(&'a Message),
    Woken(String),
    /// Another model answered than the one that should have.
    OtherModel(String),
    /// Its tool gets no answer, and tries again.
    Retrying(Retry, &'a str),
    Step(&'a Step, &'a str),
    /// Several files that were read one after the other.
    Read(Vec<&'a str>, bool),
    Over(&'a Session, Tokens),
    /// A task that is over, and who was on it if anybody was.
    Worker(&'a Task, Option<&'a Session>),
    Instrument(&'a Instrument),
    /// What was done between two messages, and whether the keeper is still at it.
    Work(Vec<Entry<'a>>, bool),
}

/// How much the talk shows of what the keeper did. Ctrl+O goes from one to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shown {
    /// What was said, and one line for all that was done in between.
    Talk,
    /// Each step, with the first lines of what it printed.
    Steps,
    /// All that it printed.
    Whole,
}

impl Shown {
    pub fn next(self) -> Self {
        match self {
            Self::Talk => Self::Steps,
            Self::Steps => Self::Whole,
            Self::Whole => Self::Talk,
        }
    }
}

/// The talk in its order.
pub(super) fn entries<'a>(v: &'a View, streams: &'a Streams) -> Vec<Entry<'a>> {
    let mut all: Vec<(DateTime<Utc>, Entry)> = Vec::new();
    let goal_at = v.goal_at.unwrap_or(DateTime::UNIX_EPOCH);
    // Nobody goes back to what was wanted before a `/goal`, and it stays where it was said.
    let earlier = |at: DateTime<Utc>, goal: &'a str| Entry {
        is_now: false,
        id: format!("before {}", at.timestamp_micros()),
        what: Thing::Goal(goal),
    };
    let reworded = v.earlier_goals.iter();
    all.extend(reworded.map(|(at, goal)| (*at, earlier(*at, goal))));
    // The work began without a talk: what the goal was stays at the top, unless it was said later.
    if let Some(Turn {
        at,
        to: TurnTo::Talk { goal, .. },
    }) = v.turns.first()
    {
        if v.earlier_goals.first().is_none_or(|(said, _)| said > at) {
            let top = DateTime::UNIX_EPOCH;
            all.push((top, earlier(top, goal)));
        }
    }
    // A goal that came out of a talk stands on a page of its own, and here once it was put in other
    // words.
    let is_in_talk = !v.is_draft && (v.turns.is_empty() || v.goal_at.is_some());
    if let Some(goal) = v.goal.as_deref().filter(|_| is_in_talk) {
        all.push((
            goal_at,
            Entry {
                is_now: false,
                id: format!("{GOAL} {}", goal_at.timestamp_micros()),
                what: Thing::Goal(goal),
            },
        ));
    }
    let said = |m: &'a Message| Entry {
        is_now: false,
        id: m.id.clone(),
        what: Thing::Said(m),
    };
    for m in v.messages.iter().filter(|m| m.who == Who::Owner) {
        all.push((m.at, said(m)));
    }

    let sessions: Vec<&Session> = keepers(v).collect();
    let words: Vec<&Message> = v.messages.iter().filter(|m| m.who == Who::Keeper).collect();
    let mut words = &words[..];
    for (i, session) in sessions.iter().enumerate() {
        let first = all.len();
        let until = sessions.get(i + 1).map(|next| next.started_at);
        let is_later = |m: &&Message| until.is_some_and(|until| m.at >= until);
        let own = words.iter().position(is_later).unwrap_or(words.len());
        let (mut its, later) = words.split_at(own);
        words = later;
        // The owner went back to before a part of it: what it did after that is gone.
        let forgotten = v.forgotten.iter().filter(|(from, to)| {
            session.started_at < *to && session.ended_at.is_none_or(|end| *from < end)
        });
        let forgotten = forgotten.map(|(from, _)| *from).min();
        // A step comes after what was there when it was seen, or else after what was said before.
        let mut at = session.started_at;
        let activity = streams.of(session);
        let is_over = session.state == SessionState::Ended;
        if let Some(why) = woken_by(session).filter(|_| activity.is_some() && !is_forgotten(v, at))
        {
            let woken = Entry {
                id: format!("{} woken", session.id),
                is_now: false,
                what: Thing::Woken(why),
            };
            all.push((at, woken));
        }
        let steps = activity.map_or(&[][..], |a| &a.steps);
        for did in steps_of(session, steps, is_over) {
            let seen = streams.seen(session, did.step);
            let is_gone = match (forgotten, seen) {
                (None, _) => false,
                (Some(from), Some(seen)) => seen >= from,
                // What was there before that stays, and what stands before words that stay.
                (Some(from), None) => {
                    let was_there = streams.since(session).is_some_and(|since| since < from);
                    !was_there && its.first().is_none_or(|m| m.at >= from)
                }
            };
            // The window may have looked again only long after the session was over.
            let end = session.ended_at.or(until);
            let seen = seen.map(|seen| end.map_or(seen, |end| seen.min(end)));
            at = at.max(seen.unwrap_or(at));
            // The words are on record. Those before them were told in a way that is not known.
            let told = did.told(its);
            let (before, those) = its[..told.end].split_at(told.start);
            its = &its[told.end..];
            for m in before {
                at = at.max(m.at);
                all.push((at, said(m)));
            }
            if let Some(entry) = did.entry.filter(|_| !is_gone) {
                all.push((at, entry));
            }
            for m in those {
                at = at.max(m.at);
                all.push((at, said(m)));
            }
            // What it does after it heard the owner stands under their words.
            if did.has_heard {
                let mut later = v
                    .messages
                    .iter()
                    .filter(|m| m.who == Who::Owner && m.at > at);
                at = later.next().map_or(at, |m| m.at);
            }
        }
        for m in its {
            at = at.max(m.at);
            all.push((at, said(m)));
        }
        if let Some(activity) = activity.filter(|_| forgotten.is_none()) {
            let at = session.ended_at.unwrap_or(at).max(at);
            if let Some(other) = other_model(streams, session) {
                let other = Entry {
                    id: format!("{} {other}", session.id),
                    is_now: false,
                    what: Thing::OtherModel(other),
                };
                all.push((at, other));
            }
            // It goes on now, so it stands after everything, also after what the owner wrote since.
            let now = DateTime::<Utc>::MAX_UTC;
            all.extend(retrying(session, activity).map(|e| (now, e)));
            // One that talked has mostly waited: how long says nothing.
            let has_talked = v.is_talk_at(session.started_at);
            if is_over && (!has_talked || trouble(session).is_some()) {
                let over = Entry {
                    id: format!("{} over", session.id),
                    is_now: false,
                    what: Thing::Over(session, activity.tokens),
                };
                all.push((at, over));
            }
        }
        // A `/start` or a `/goal` ends it a moment later: what it did stands above that all the same.
        if let Some(turn) = v.turns.iter().find(|turn| turn.at > session.started_at) {
            let did = all[first..].iter_mut();
            let did = did.filter(|(_, entry)| !matches!(entry.what, Thing::Said(_)));
            did.for_each(|(at, _)| *at = turn.at.min(*at));
        }
    }
    let is_over = |t: &&Task| matches!(t.state, TaskState::Ended | TaskState::Stopped);
    for task in v.tasks.iter().filter(is_over) {
        let session = sessions_of(v, &task.id).last();
        let by = session.map_or("nobody", |s| &s.id);
        let entry = Entry {
            is_now: false,
            id: format!("{} {by} over", task.id),
            what: Thing::Worker(task, session),
        };
        let ended = session.and_then(|s| s.ended_at);
        let at = ended.unwrap_or(task.at);
        // In a talk no task ends by itself: the `/goal` before it did that.
        let turn = v.turns.iter().rfind(|turn| turn.at <= at);
        let ended_by = turn.filter(|turn| turn.to != TurnTo::Work);
        all.push((ended_by.map_or(at, |turn| turn.at), entry));
    }
    for o in &v.instruments {
        let id = format!("{} {}", o.id, o.at.timestamp_micros());
        let what = Thing::Instrument(o);
        all.push((
            o.at,
            Entry {
                id,
                what,
                is_now: false,
            },
        ));
    }
    // The last ones, so that what a turn ended stands above it.
    for (i, turn) in v.turns.iter().enumerate() {
        let id = match turn.to {
            TurnTo::Work => START_ID,
            TurnTo::Talk { .. } => "opened",
        };
        let entry = Entry {
            is_now: false,
            id: format!("{id} {}", turn.at.timestamp_micros()),
            what: Thing::Turn(&turn.to, i > 0),
        };
        all.push((turn.at, entry));
    }
    all.sort_by_key(|(at, _)| *at);
    all.into_iter().map(|(_, entry)| entry).collect()
}

/// The same with one entry for all that was done between two messages.
pub(super) fn folded<'a>(v: &View, entries: Vec<Entry<'a>>) -> Vec<Entry<'a>> {
    let answers = [answers(v, &entries), unsaid(v, &entries)].concat();
    let is_live = |s: &Session| s.state == SessionState::Started && v.running && !v.is_owners_turn;
    let is_live = keepers(v).last().is_some_and(is_live);
    let mut all = Vec::new();
    let mut work: Vec<Entry> = Vec::new();
    let put = |work: &mut Vec<Entry<'a>>, all: &mut Vec<Entry<'a>>, is_live: bool| {
        if let Some(first) = work.first() {
            all.push(Entry {
                id: first.id.clone(),
                is_now: is_live || work.iter().any(|e| e.is_now),
                what: Thing::Work(std::mem::take(work), is_live),
            });
        }
    };
    for entry in entries {
        let is_talk = matches!(
            entry.what,
            Thing::Goal(_) | Thing::Turn(..) | Thing::Said(_)
        );
        if is_talk || answers.contains(&entry.id) {
            put(&mut work, &mut all, false);
            all.push(entry);
        } else if !is_goal_written(&entry) {
            work.push(entry);
        }
    }
    put(&mut work, &mut all, is_live);
    // Nothing to tell of it, such as only what woke the keeper.
    all.retain(|e| match &e.what {
        Thing::Work(work, is_live) => *is_live || done(work) != (None, Vec::new()),
        _ => true,
    });
    all
}

/// The keeper wrote down the goal of a draft: the window shows it, and that it changes.
fn is_goal_written(entry: &Entry) -> bool {
    match &entry.what {
        Thing::Step(
            Step {
                what: What::Edit { path, .. } | What::Write { path, .. },
                ..
            },
            _,
        ) => Path::new(path).file_name() == Some(GOAL_FILE.as_ref()),
        _ => false,
    }
}

/// The same for a talk about a draft, in which one session answers many times: its last words before
/// each turn of the owner, when it told them nothing with `./ask say`.
fn unsaid(v: &View, entries: &[Entry]) -> Vec<String> {
    let (mut all, mut last, mut has_told) = (Vec::new(), None, false);
    // Only while the goal was worked out.
    let mut is_talk = v.is_talk_at(DateTime::UNIX_EPOCH);
    for entry in entries {
        match &entry.what {
            Thing::Said(m) if m.who == Who::Keeper => has_told = true,
            Thing::Step(step, _) if is_talk && matches!(step.what, What::Said(_)) => {
                last = Some(&entry.id);
            }
            Thing::Said(_) | Thing::Turn(..) => {
                all.extend(last.take().filter(|_| !has_told).cloned());
                has_told = false;
            }
            _ => {}
        }
        if let Thing::Turn(to, _) = entry.what {
            is_talk = *to != TurnTo::Work;
        }
    }
    all.extend(last.filter(|_| v.is_owners_turn && !has_told).cloned());
    all
}

/// The last words of each session that the owner woke and that told them nothing with `./ask say`:
/// they may be the answer.
fn answers(v: &View, entries: &[Entry]) -> Vec<String> {
    let is_silent = |s: &&Session| {
        let by_owner = |part: &str| part.starts_with("the owner ");
        let is_asked = s.why.as_deref().is_none_or(|w| w.split("; ").any(by_owner));
        let during = |m: &&Message| m.at >= s.started_at && s.ended_at.is_none_or(|e| m.at <= e);
        let has = |who: Who| v.messages.iter().filter(during).any(|m| m.who == who);
        s.state == SessionState::Ended && (is_asked || has(Who::Owner)) && !has(Who::Keeper)
    };
    let last = |s: &Session| {
        let its = |e: &&Entry| {
            let is_said = matches!(
                e.what,
                Thing::Step(
                    Step {
                        what: What::Said(_),
                        ..
                    },
                    _
                )
            );
            is_said && e.is(&s.id)
        };
        entries.iter().rev().find(its).map(|e| e.id.clone())
    };
    keepers(v).filter(is_silent).filter_map(last).collect()
}

/// What the sessions that are over took, and what was done: "12 commands", "2 tasks done".
fn done(work: &[Entry]) -> (Option<(TimeDelta, u64)>, Vec<String>) {
    let mut took: Option<(TimeDelta, u64)> = None;
    let (mut commands, mut others, mut ended, mut stopped) = (0, 0, 0, 0);
    let (mut read, mut changed, mut instruments) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for entry in work {
        match &entry.what {
            Thing::Over(session, its) => {
                let end = session.ended_at.unwrap_or(session.started_at);
                let (time, tokens) = took.unwrap_or_default();
                took = Some((time + (end - session.started_at), tokens + its.new));
            }
            Thing::Read(paths, _) => read.extend(paths.iter().copied()),
            Thing::Step(step, _) => match &step.what {
                What::Command { .. } => commands += 1,
                What::Read { path } => {
                    read.insert(path);
                }
                What::Edit { path, .. } | What::Write { path, .. } => {
                    changed.insert(path.as_str());
                }
                What::Other { .. } => others += 1,
                What::Said(_) => {}
            },
            Thing::Worker(task, _) if task.state == TaskState::Stopped => stopped += 1,
            Thing::Worker(..) => ended += 1,
            Thing::Instrument(o) => {
                instruments.insert(o.name.as_str());
            }
            Thing::Goal(_)
            | Thing::Turn(..)
            | Thing::Said(_)
            | Thing::Woken(_)
            | Thing::OtherModel(_)
            | Thing::Retrying(..)
            | Thing::Work(..) => {}
        }
    }
    let counts = [
        (commands, "command", ""),
        (read.len(), "file", " read"),
        (changed.len(), "file", " changed"),
        (others, "other step", ""),
        (instruments.len(), "instrument", " set"),
        (ended, "task", " done"),
        (stopped, "task", " stopped"),
    ];
    let counts = counts.into_iter().filter(|(n, ..)| *n > 0);
    let counts = counts.map(|(n, what, how)| format!("{}{how}", count(n, what)));
    (took, counts.collect())
}

/// What a worker was asked, and what it did.
pub(super) fn entries_of<'a>(v: &'a View, streams: &'a Streams, task: &'a Task) -> Vec<Entry<'a>> {
    let goal = Entry {
        id: format!("{} asked", task.id),
        is_now: false,
        what: Thing::Goal(&task.text),
    };
    let mut all = vec![goal];
    for session in sessions_of(v, &task.id) {
        let is_over = session.state == SessionState::Ended;
        let activity = streams.of(session);
        let steps = activity.map_or(&[][..], |a| &a.steps);
        let did = steps_of(session, steps, is_over).into_iter();
        all.extend(did.filter_map(|did| did.entry));
        all.extend(activity.and_then(|a| retrying(session, a)));
        if is_over {
            let tokens = activity.map(|a| a.tokens).unwrap_or_default();
            all.push(Entry {
                id: format!("{} over", session.id),
                is_now: false,
                what: Thing::Over(session, tokens),
            });
        }
    }
    all
}

/// `big-5 answered in place of big-6.` While a session is at work only its stream says so.
pub(super) fn other_model(streams: &Streams, session: &Session) -> Option<String> {
    let mut session = session.clone();
    if session.answered.is_none() {
        let seen = &streams.of(&session)?.models;
        note_who_answered(&mut session, seen);
    }
    let (model, of) = session.answered.zip(session.in_place_of)?;
    Some(clean(&format!("{model} answered in place of {of}.")))
}

/// What stands after the last step of a session that gets no answer.
fn retrying<'a>(session: &'a Session, activity: &Activity) -> Option<Entry<'a>> {
    let is_over = session.state == SessionState::Ended;
    let retry = activity.retry.filter(|_| !is_over)?;
    Some(Entry {
        id: format!("{} {retry}", session.id),
        is_now: true,
        what: Thing::Retrying(retry, &session.account),
    })
}

/// What a session does right now, in a few words.
pub(super) fn doing(v: &View, streams: &Streams, session: &Session) -> Option<String> {
    let activity = streams.of(session)?;
    if let Some(retry) = activity.retry {
        return Some(retry.to_string());
    }
    let step = activity.steps.last()?;
    let page = Page {
        width: 200,
        is_whole: false,
        view: v,
    };
    let is_now = step.state == StepState::Running;
    let (head, verb) = page.head(step, is_now);
    Some(match &step.what {
        What::Said(text) => first_line(text).to_string(),
        // The end of a path says most, and there is little room.
        What::Read { path } | What::Edit { path, .. } | What::Write { path, .. } => {
            let name = Path::new(path).file_name().unwrap_or_default();
            format!("{verb} {}", clean(&name.to_string_lossy()))
        }
        _ => head,
    })
}

/// The owner went back to before this.
fn is_forgotten(v: &View, at: DateTime<Utc>) -> bool {
    v.forgotten.iter().any(|(from, to)| *from <= at && at < *to)
}

/// What woke the keeper, when it was not the owner.
fn woken_by(session: &Session) -> Option<String> {
    let own = |part: &&str| {
        let known = ["the goal is new", "the owner ", "your last session"];
        !known.iter().any(|k| part.starts_with(k))
    };
    let why = session.why.as_deref()?.split("; ").filter(own);
    Some(why.collect::<Vec<_>>().join("; ")).filter(|w| !w.is_empty())
}

/// What stands in the talk for one step, or for several that belong together.
struct Did<'a> {
    /// The place of the first one.
    step: usize,
    entry: Option<Entry<'a>>,
    /// How often the keeper told the owner something in it.
    says: usize,
    /// The commands in which it did.
    line: &'a str,
    /// It waited for the owner, and they wrote.
    has_heard: bool,
    is_failed: bool,
}

impl Did<'_> {
    /// Which of the words that wait were told in it.
    fn told(&self, words: &[&Message]) -> Range<usize> {
        if self.says == 0 {
            return 0..0;
        }
        let letters = |text: &str| -> String {
            let all = text.chars().filter(|c| c.is_alphanumeric());
            all.take(LETTERS).collect()
        };
        // Marks and spaces can be written in many ways for a shell.
        let line: String = self.line.chars().filter(|c| c.is_alphanumeric()).collect();
        let is_in = |m: &&Message| {
            let words = letters(&m.text);
            !words.is_empty() && line.contains(&words)
        };
        match words.iter().position(is_in) {
            Some(first) => first..(first + self.says).min(words.len()),
            // It failed before it told anything.
            None if self.is_failed => 0..0,
            None => 0..self.says.min(words.len()),
        }
    }
}

/// The id of the entry of the start. No record has one like it.
pub(super) const START_ID: &str = "start";

/// So many letters tell one message from another.
const LETTERS: usize = 60;

fn steps_of<'a>(session: &'a Session, steps: &'a [Step], is_over: bool) -> Vec<Did<'a>> {
    let is_running = |s: &Step| s.state == StepState::Running && !is_over;
    let mut all = Vec::new();
    let mut i = 0;
    while let Some(step) = steps.get(i) {
        let first = i;
        let mut is_now = is_running(step);
        let is_failed = step.state == StepState::Failed;
        let (mut says, mut line, mut is_hidden) = (0, "", false);
        let mut has_heard = false;
        i += 1;
        let what = match &step.what {
            What::Read { path } => {
                let mut paths = vec![path.as_str()];
                let mut is_failed = step.state == StepState::Failed;
                while let Some(next @ Step { what, .. }) = steps.get(i) {
                    let What::Read { path } = what else { break };
                    paths.push(path);
                    is_failed &= next.state == StepState::Failed;
                    is_now |= is_running(next);
                    i += 1;
                }
                // The next one may belong to them.
                is_now |= i == steps.len() && !is_over;
                Thing::Read(paths, is_failed)
            }
            What::Command {
                line: whole,
                output,
            } => {
                let commands = commands(whole);
                line = whole.as_str();
                says = commands.iter().filter(|c| is_say(c)).count();
                let waits = commands.iter().filter(|c| is_wait(c)).count();
                has_heard = waits > 0 && output.contains("The owner wrote");
                // What it does beside that is shown. A wait that its tool breaks off is begun again.
                let is_all = says + waits > 0 && says + waits == commands.len();
                is_hidden = is_all && (waits > 0 || !is_failed);
                Thing::Step(step, &session.account)
            }
            _ => Thing::Step(step, &session.account),
        };
        let entry = Entry {
            id: format!("{} {first}", session.id),
            is_now,
            what,
        };
        all.push(Did {
            step: first,
            entry: (!is_hidden).then_some(entry),
            says,
            line,
            has_heard,
            is_failed,
        });
    }
    all
}

/// The commands of a line for the shell, one by one. Good enough to find `./ask say` among them.
fn commands(line: &str) -> Vec<&str> {
    let mut all = Vec::new();
    let (mut start, mut quote, mut is_escaped) = (0, None, false);
    let mut before = ' ';
    for (i, c) in line.char_indices() {
        match (quote, c) {
            _ if is_escaped => is_escaped = false,
            (Some('"') | None, '\\') => is_escaped = true,
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            // Not the one of `2>&1`.
            (None, '\n' | ';' | '|' | '&') if before != '>' => {
                all.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        before = c;
    }
    all.push(&line[start..]);
    all.retain(|c| !c.trim().is_empty());
    all
}

fn is_say(command: &str) -> bool {
    matches!(asked(command)[..], ["say" | "give", ..])
}

/// Whether it waits for the owner: the window says that it is their turn.
fn is_wait(command: &str) -> bool {
    matches!(asked(command)[..], ["wait", "owner", ..])
}

/// What a command asks of hx, word by word. Nothing when it is another program.
fn asked(command: &str) -> Vec<&str> {
    let mut words = command.split_whitespace();
    // `./ask` from the folder of the keeper, and another path from elsewhere.
    let program = words.next().and_then(|w| w.rsplit('/').next());
    match program {
        Some("ask") => words.collect(),
        _ => Vec::new(),
    }
}

// --- how it is written ---------------------------------------------------------------------------

/// How much is shown, and for whom.
pub(super) struct Page<'a> {
    pub width: usize,
    /// Everything that a step printed, and not only its first lines.
    pub is_whole: bool,
    pub view: &'a View,
}

impl Page<'_> {
    /// An entry with a line of air above it.
    pub fn lines(&self, entry: &Entry) -> Vec<Line<'static>> {
        let is_running = entry.is_now;
        let mut lines = vec![Line::default()];
        let faint = ink(theme::FAINT);
        match &entry.what {
            Thing::Goal(goal) => lines.extend(self.owner(goal)),
            Thing::Turn(to, is_again) => {
                let (word, words) = match to {
                    TurnTo::Work if *is_again => {
                        (START_WORD, "The work goes on. The goal is under Settings.")
                    }
                    TurnTo::Work => (START_WORD, "The work began. The goal is under Settings."),
                    TurnTo::Talk { .. } => (
                        GOAL_WORD,
                        "The work stopped. Measurements and instruments stay.",
                    ),
                };
                lines.extend(self.owner(word));
                let words = wrap(words, self.width - 4).into_iter();
                let words = words.map(|l| Line::styled(l, faint));
                lines.extend(marked("  ⎿ ", faint, words.collect()));
            }
            Thing::Said(m) if m.who == Who::Owner => lines.extend(self.owner(&m.text)),
            Thing::Said(m) => {
                let by = keepers(self.view).filter(|s| s.started_at <= m.at).last();
                let tone = by.map_or(TEXT, |s| tone_of_id(&s.account));
                lines.extend(marked("● ", ink(tone), prose(&m.text, self.width - 2)));
            }
            Thing::Woken(why) => lines.extend(self.note(&format!("Woken: {why}"), faint)),
            Thing::OtherModel(words) => lines.extend(self.note(words, faint)),
            Thing::Retrying(retry, account) => {
                let words = vec![Line::from(retry.to_string())];
                lines.extend(marked("● ", ink(tone_of_id(account)), words));
            }
            Thing::Step(step, account) => lines.extend(self.step(step, account, is_running)),
            Thing::Read(paths, failed) => lines.extend(self.read(paths, *failed, is_running)),
            Thing::Over(session, tokens) => lines.extend(self.over(session, *tokens)),
            Thing::Worker(task, session) => lines.extend(self.worker(task, *session)),
            Thing::Instrument(o) => {
                let words = format!("Instrument {}: {}", o.name, what_was_set(o));
                lines.push(Line::styled(cut(&words, self.width), faint));
            }
            Thing::Work(work, is_live) => lines.extend(self.work(work, *is_live)),
        }
        lines
    }

    /// One line for all of it, and under it that another model answered, and what goes on or what went
    /// wrong at its end.
    fn work(&self, work: &[Entry], is_live: bool) -> Vec<Line<'static>> {
        let faint = ink(theme::FAINT);
        let (took, done) = done(work);
        let words = match is_live {
            true if done.is_empty() => "At work".to_string(),
            true => format!("At work: {}", done.join(", ")),
            false => {
                let took = took.map(|(time, tokens)| match tokens {
                    0 => format!("Worked for {}", lasted(time)),
                    _ => format!("Worked for {}, {} tokens", lasted(time), many(tokens)),
                });
                took.into_iter().chain(done).collect::<Vec<_>>().join(", ")
            }
        };
        let rows = wrap(&words, self.width - 2);
        let rows = rows.into_iter().map(|r| Line::styled(r, faint)).collect();
        let mut lines = marked("● ", faint, rows);
        let is_own = |e: &&Entry| {
            matches!(
                e.what,
                Thing::Step(..) | Thing::Read(..) | Thing::Retrying(..) | Thing::Over(..)
            )
        };
        let under = match work.iter().rev().find(is_own) {
            Some(Entry { what, is_now, .. }) if is_live => {
                let words = match what {
                    Thing::Step(
                        Step {
                            what: What::Said(text),
                            ..
                        },
                        _,
                    ) => {
                        let words = prose(text, self.width - 4).into_iter().next();
                        words.map_or(String::new(), |l| l.to_string())
                    }
                    Thing::Step(step, _) => self.head(step, *is_now).0,
                    Thing::Retrying(retry, _) => retry.to_string(),
                    Thing::Read(paths, _) => {
                        let verb = if *is_now { "Reading" } else { "Read" };
                        let path = paths.last().map_or(String::new(), |p| self.short(p));
                        format!("{verb} {path}")
                    }
                    _ => String::new(),
                };
                let words = cut(first_line(&words), self.width - 4);
                Some(Line::styled(words, faint)).filter(|l| l.width() > 0)
            }
            Some(Entry {
                what: Thing::Over(session, _),
                ..
            }) => trouble(session).map(|w| failed(&w)),
            _ => None,
        };
        let other = work.iter().rev().find_map(|e| match &e.what {
            Thing::OtherModel(words) => Some(Line::styled(words.clone(), faint)),
            _ => None,
        });
        let under = other
            .into_iter()
            .chain(under)
            .flat_map(|line| match line.width() {
                wide if wide > self.width - 4 => {
                    let rows = wrap(&line.to_string(), self.width - 4);
                    rows.into_iter()
                        .map(|r| Line::styled(r, line.style))
                        .collect()
                }
                _ => vec![line],
            });
        lines.extend(marked("  ⎿ ", faint, under.collect()));
        lines
    }

    /// The words of the one who asks stand on a surface of their own.
    fn owner(&self, text: &str) -> Vec<Line<'static>> {
        let rows = wrap(text.trim(), self.width.saturating_sub(3));
        let rows = rows.into_iter().map(|r| Line::styled(r, ink(TEXT)));
        let mut rows = marked("› ", ink(theme::MUTE), rows.collect());
        for row in &mut rows {
            row.style = Style::default().bg(theme::SAID);
        }
        rows
    }

    fn note(&self, words: &str, style: Style) -> Vec<Line<'static>> {
        let rows = wrap(words, self.width);
        rows.into_iter().map(|r| Line::styled(r, style)).collect()
    }

    fn step(&self, step: &Step, account: &str, is_running: bool) -> Vec<Line<'static>> {
        let is_failed = step.state == StepState::Failed;
        let mark = match step.state {
            StepState::Failed => ink(theme::STOP),
            _ => ink(theme::FAINT),
        };
        if let What::Said(text) = &step.what {
            return marked("● ", ink(theme::FAINT), prose(text, self.width - 2));
        }
        let (head, verb) = self.head(step, is_running);
        let mut head = wrap(&head, self.width - 2);
        let most = if self.is_whole {
            usize::MAX
        } else {
            COMMAND_LINES
        };
        if head.len() > most {
            head.truncate(most);
            let last = head.last_mut().expect("a line");
            *last = cut(&format!("{last} …"), self.width - 2);
        }
        let mut rows: Vec<Line> = head.into_iter().map(Line::from).collect();
        // The verb stands out, and the numbers of a change stand behind the file.
        if let Some(rest) = rows[0].to_string().strip_prefix(verb) {
            rows[0] = Line::from(vec![
                Span::styled(clean(verb), strong()),
                Span::raw(rest.to_string()),
            ]);
        }
        let under = match &step.what {
            What::Command { output, .. } | What::Other { output, .. } => {
                self.output(output, is_failed)
            }
            // Nothing was changed or written.
            What::Edit { .. } | What::Write { .. } if is_failed => Vec::new(),
            What::Edit { change, .. } => {
                let of = |f: fn(&Changed) -> bool| change.iter().filter(|c| f(c)).count();
                let (come, gone) = (
                    of(|c| matches!(c, Changed::In(_))),
                    of(|c| matches!(c, Changed::Out(_))),
                );
                if come + gone > 0 {
                    let last = rows.last_mut().expect("a line");
                    last.push_span(numbers(come, gone));
                }
                self.change(change)
            }
            What::Write { text, .. } => {
                let text = text.as_deref().unwrap_or_default();
                if !text.is_empty() {
                    let words = format!("  {}", count(text.lines().count(), "line"));
                    let last = rows.last_mut().expect("a line");
                    last.push_span(Span::styled(words, ink(theme::FAINT)));
                }
                match self.is_whole {
                    true => self.output(text, false),
                    false => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        let mut lines = marked("● ", mark, rows);
        if is_failed && under.is_empty() {
            lines.extend(marked(
                "  ⎿ ",
                ink(theme::FAINT),
                vec![failed("It failed.")],
            ));
        }
        lines.extend(marked("  ⎿ ", ink(theme::FAINT), under));
        if step.state == StepState::Running && !is_running {
            lines.push(Line::styled("  ⎿ Cut off.", ink(theme::FAINT)));
        }
        // What goes on has the colour of its account.
        if is_running {
            lines[0].spans[0].style = ink(tone_of_id(account));
        }
        lines
    }

    /// What a step is, in one line, and the word that it begins with.
    fn head<'a>(&self, step: &'a Step, is_running: bool) -> (String, &'a str) {
        let (done, doing, about) = match &step.what {
            What::Said(text) => ("Said", "Saying", first_line(text).to_string()),
            What::Command { line, .. } => ("Ran", "Running", line.trim().to_string()),
            What::Read { path } => ("Read", "Reading", self.short(path)),
            What::Edit { path, .. } => ("Edited", "Editing", self.short(path)),
            What::Write { path, .. } => ("Wrote", "Writing", self.short(path)),
            What::Other { name, about, .. } => (name.as_str(), name.as_str(), about.clone()),
        };
        let verb = if is_running { doing } else { done };
        (format!("{verb} {}", clean(&about)), verb)
    }

    fn read(&self, paths: &[&str], is_failed: bool, is_running: bool) -> Vec<Line<'static>> {
        let verb = if is_running { "Reading" } else { "Read" };
        let mark = if is_failed { theme::STOP } else { theme::FAINT };
        let mut names: Vec<String> = paths.iter().map(|p| self.short(p)).collect();
        names.dedup();
        let what = match &names[..] {
            [one] => one.clone(),
            _ if is_running => names.last().cloned().unwrap_or_default(),
            all => count(all.len(), "file"),
        };
        let head = vec![
            Span::styled(verb, strong()),
            Span::raw(format!(" {}", cut(&what, self.width.saturating_sub(12)))),
        ];
        let mut lines = marked("● ", ink(mark), vec![Line::from(head)]);
        if is_failed && !is_running {
            lines.extend(marked(
                "  ⎿ ",
                ink(theme::FAINT),
                vec![failed("It failed.")],
            ));
        } else if names.len() > 1 && !is_running {
            let all = names.join(", ");
            let rows = match self.is_whole {
                true => wrap(&all, self.width - 4),
                false => vec![cut(&all, self.width - 4)],
            };
            let faint = ink(theme::FAINT);
            let rows = rows.into_iter().map(|r| Line::styled(r, faint)).collect();
            lines.extend(marked("  ⎿ ", faint, rows));
        }
        lines
    }

    /// The first lines of what a step printed. Of one that failed the last, which say why.
    fn output(&self, output: &str, is_failed: bool) -> Vec<Line<'static>> {
        let output = plain(output);
        let all: Vec<&str> = output.trim_end().lines().collect();
        let all = match all.iter().position(|l| !l.trim().is_empty()) {
            Some(first) => &all[first..],
            None => return Vec::new(),
        };
        let style = if is_failed {
            ink(theme::STOP)
        } else {
            ink(theme::FAINT)
        };
        let width = self.width - 4;
        if self.is_whole {
            let rows = all.iter().flat_map(|l| fold(l, width));
            return rows.map(|r| Line::styled(r, style)).collect();
        }
        let most = if is_failed {
            FAILED_LINES
        } else {
            OUTPUT_LINES
        };
        // One line more is shorter than to say that there is one.
        let most = if all.len() == most + 1 {
            most + 1
        } else {
            most
        };
        let left = all.len().saturating_sub(most);
        let shown = if is_failed {
            &all[left..]
        } else {
            &all[..all.len() - left]
        };
        let mut rows: Vec<Line> = shown
            .iter()
            .map(|l| Line::styled(cut(l, width), style))
            .collect();
        if left > 0 {
            let more = Line::styled(more(left), ink(theme::FAINT));
            rows.insert(if is_failed { 0 } else { rows.len() }, more);
        }
        rows
    }

    fn change(&self, change: &[Changed]) -> Vec<Line<'static>> {
        // Empty lines around a change say nothing.
        let is_blank = |c: &Changed| matches!(c, Changed::Same(l) if l.trim().is_empty());
        let start = change.iter().take_while(|c| is_blank(c)).count();
        let end = change.iter().rev().take_while(|c| is_blank(c)).count();
        let change = &change[start..(change.len() - end).max(start)];
        let width = self.width - 4;
        let most = if self.is_whole {
            usize::MAX
        } else {
            CHANGE_LINES
        };
        let left = change.len().saturating_sub(most);
        let shown = &change[..change.len() - left];
        let mut rows: Vec<Line> = Vec::new();
        for c in shown {
            rows.extend(changed(c, width, self.is_whole));
        }
        if left > 0 {
            rows.push(Line::styled(more(left), ink(theme::FAINT)));
        }
        rows
    }

    fn over(&self, session: &Session, tokens: Tokens) -> Vec<Line<'static>> {
        let name = self.view.name_of(&session.account);
        let took = session.ended_at.map(|end| end - session.started_at);
        let took = took.map_or(String::new(), |t| format!(" for {}", lasted(t)));
        let mut words = format!("{name} worked{took}");
        if tokens != Tokens::default() {
            words += &format!(", {} tokens", many(tokens.new));
            if tokens.cached > 0 {
                words += &format!(" and {} from its cache", many(tokens.cached));
            }
        }
        words.push('.');
        let mut lines = self.note(&words, ink(theme::FAINT));
        let why = trouble(session).map(|why| wrap(&why, self.width));
        let rows = why.unwrap_or_default();
        lines.extend(rows.into_iter().map(|r| Line::styled(r, ink(theme::STOP))));
        lines
    }

    fn worker(&self, task: &Task, session: Option<&Session>) -> Vec<Line<'static>> {
        let (account, tone) = match session {
            Some(s) => (self.view.name_of(&s.account), tone_of_id(&s.account)),
            None => (String::new(), theme::FAINT),
        };
        let (did, words) = match task.state {
            TaskState::Stopped => ("stopped", task.why.as_deref()),
            _ => ("done", task.said.as_deref().or(task.why.as_deref())),
        };
        let head = Line::from(vec![
            Span::styled(format!("Task {} {did}", task.id), strong()),
            Span::styled(format!("  {account}"), ink(theme::FAINT)),
        ]);
        let mut lines = marked("● ", ink(tone), vec![head]);
        let words = words.unwrap_or_default().trim();
        let words = match self.is_whole && !words.is_empty() {
            true => prose(words, self.width - 4),
            false => self.output(words, false),
        };
        lines.extend(marked("  ⎿ ", ink(theme::FAINT), words));
        lines
    }

    /// A path as the owner would say it.
    fn short(&self, path: &str) -> String {
        let own = self.view.home.as_deref().and_then(keeper_folder);
        let path = Path::new(path);
        let short = own.and_then(|own| path.strip_prefix(own).ok());
        if let Some(short) = short {
            return clean(&short.to_string_lossy());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        match home.and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
            Some(short) => clean(&format!("~/{}", short.to_string_lossy())),
            None => clean(&path.to_string_lossy()),
        }
    }
}

/// Why a session ended before its time.
fn trouble(session: &Session) -> Option<String> {
    let own = session.words.as_deref().map(first_line).unwrap_or_default();
    Some(match session.end? {
        SessionEnd::Interrupted => "You stopped it.".to_string(),
        SessionEnd::Failed if own.is_empty() => "It failed.".to_string(),
        SessionEnd::Failed => format!("It failed: {own}"),
        SessionEnd::Limit if [STOPPED_EARLY, NO_NUMBER, BILLED].contains(&own) => {
            format!("I stopped it: {own}.")
        }
        SessionEnd::Limit => "The account is used up.".to_string(),
        SessionEnd::SignedOut => "The account is signed out.".to_string(),
        _ => return None,
    })
}

/// `  +3 −1`, behind the name of a file.
pub(super) fn numbers(come: usize, gone: usize) -> Span<'static> {
    Span::styled(format!("  +{come} −{gone}"), ink(theme::FAINT))
}

/// A line of a change: whole, or as much of it as one line holds.
pub(super) fn changed(c: &Changed, width: usize, is_whole: bool) -> Vec<Line<'static>> {
    let (line, tone) = match c {
        Changed::Same(l) => (format!("  {l}"), theme::FAINT),
        Changed::Out(l) => (format!("- {l}"), theme::OUT),
        Changed::In(l) => (format!("+ {l}"), theme::IN),
        Changed::Gap => ("⋯".to_string(), theme::FAINT),
    };
    let rows = match is_whole {
        true => fold(&line, width),
        false => vec![cut(&line, width)],
    };
    let rows = rows.into_iter().map(|l| Line::styled(l, ink(tone)));
    rows.collect()
}

fn more(lines: usize) -> String {
    format!("… {}{MORE}", count(lines, "more line"))
}

const MORE: &str = " (ctrl+o)";

/// Whether this line says that there is more.
pub(super) fn is_cut(line: &Line) -> bool {
    line.spans.last().is_some_and(|s| s.content.ends_with(MORE))
}

fn failed(words: &str) -> Line<'static> {
    Line::styled(words.to_string(), ink(theme::STOP))
}

pub(super) fn strong() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

/// The first line begins with `mark`, and the others stand under its words.
pub(super) fn marked(mark: &str, style: Style, rows: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let room = " ".repeat(crate::text::width(mark));
    let rows = rows.into_iter().enumerate().map(|(i, mut row)| {
        let begin = match i {
            0 => Span::styled(mark.to_string(), style),
            _ => Span::raw(room.clone()),
        };
        // The style of a whole line is for its words.
        let own = std::mem::take(&mut row.style);
        for span in &mut row.spans {
            span.style = own.patch(span.style);
        }
        row.spans.insert(0, begin);
        row
    });
    rows.collect()
}

/// What a program printed, without its colours, and of a line that it wrote over only the last.
fn plain(output: &str) -> String {
    let mut text = String::with_capacity(output.len());
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            text.push(c);
            continue;
        }
        match chars.next() {
            // Up to the letter that ends it.
            Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            Some(']') => {
                let end = chars.by_ref().find(|c| ['\u{7}', '\u{1b}'].contains(c));
                if end == Some('\u{1b}') {
                    chars.next_if_eq(&'\\');
                }
            }
            // The letters that are used, such as `ESC ( B`.
            Some('(' | ')' | '*' | '+' | '#' | '%') => {
                chars.next();
            }
            _ => {}
        }
    }
    let last = |line: &str| {
        let line = line.trim_end_matches('\r');
        line.rsplit('\r').next().unwrap_or_default().to_string()
    };
    text.split('\n').map(last).collect::<Vec<_>>().join("\n")
}

/// `42s`, `3m 05s`, `2h 10m`.
pub(super) fn lasted(time: TimeDelta) -> String {
    let s = time.num_seconds().max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

/// `950`, `21.5k`, `1.2M`.
pub(super) fn many(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_949 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// `You go back to what you said at 14:02.`
pub(super) fn going_back(v: &View, to: &str, now: DateTime<Utc>) -> String {
    let there = v.messages.iter().find(|m| m.id == to);
    match there {
        Some(m) => format!("Instead of what you said at {}.", clock(m.at, now)),
        None => "The goal in other words.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_program_printed_is_only_text() {
        let output = "\u{1b}[31mred\u{1b}[0m\r\n10 %\r100 %\n\u{1b}]0;title\u{7}end";
        assert_eq!(plain(output), "red\n100 %\nend");
        assert_eq!(
            plain("\u{1b}(B\u{1b}[mPassed \u{1b}]8;;x\u{1b}\\link"),
            "Passed link"
        );
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!([950, 21_460, 999_999].map(many), ["950", "21.5k", "1.0M"]);
        let times = [42, 185, 7800].map(|s| lasted(TimeDelta::seconds(s)));
        assert_eq!(times, ["42s", "3m 05s", "2h 10m"]);
    }

    #[test]
    fn telling_the_owner_is_no_step_of_its_own() {
        let says = |line: &str| {
            let all = commands(line);
            (all.iter().filter(|c| is_say(c)).count(), all.len())
        };
        assert_eq!(
            says("./ask say \"One; \\\"two\\\" && three.\" 2>&1"),
            (1, 1)
        );
        assert_eq!(says("cd /a && ask say x"), (1, 2));
        assert_eq!(says("../ask say x; /a/b/ask give t1.1 x"), (2, 2));
        assert_eq!(says("task say x; ask task x"), (0, 2));
        assert_eq!(
            says("./ask say \"a\nb\"\n./ask give t1.1 'It is there.'"),
            (2, 2)
        );
        assert_eq!(says("./ask task \"ask say\"; echo 'ask say x'"), (0, 2));
    }
}
