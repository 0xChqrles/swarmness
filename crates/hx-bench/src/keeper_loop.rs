//! What the engine does for the keeper and the workers of a goal
//! (`docs/spec/keeper.md`, `docs/spec/accounts.md`).
//!
//! The ledger holds everything that has to outlive this process. What is only in memory (the live
//! sessions, their clocks, the calls and services of the instruments) is made again by
//! [`Engine::with_keeper`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use hx_adapters::accounts::{
    after, how_it_ended, note_billing, note_limits, note_no_answer, pick, place, usual_effort,
    Account, KeeperChoice, Pick, Tools, Want, BILLED, REST, STOPPED_EARLY, VENDORS,
};
use hx_adapters::activity::Activity;
#[cfg(target_os = "linux")]
use hx_adapters::proc::started_at;
use hx_adapters::stream::{Billing, Lines, Retry};
use hx_adapters::types::{
    is_same_model, LegStartSpec, Models, NormalEventKind, ParsedStream, ProviderKind, SessionHandle,
};
use hx_adapters::{is_process_group_alive, stop_process_group, Adapter};
use hx_core::keeper::{
    calls, instruments, instruments_in_use, is_draft, messages, next_id, sessions, status, talk,
    tasks, versions, wakes, went_back, Call, Course, Instrument, Message, Role, Session,
    SessionEnd, SessionState, Talk, Task, TaskState, TurnTo, Version, Wake, WentBack, Who, CUT_OFF,
    ENDED, GOAL, PAGE, SAID_MAX_BYTES, START,
};
use hx_core::{is_open, Ledger};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::{self, ago};
use crate::awake::Awake;
use crate::calls::{by_end, Running, Waiting};
use crate::common::{
    atomic_write_bytes, atomic_write_json, plain, remove_tree_force, truncate_str_chars,
    BenchError, Result,
};
use crate::control::FINISH;
use crate::engine::Engine;
use crate::goal::{stop_tasks, FOR_THE_GOAL};
use crate::instrument::{copy_folder, instrument_dir};
use crate::keeper_prompt::{
    about_images, about_reopened, draft_prompt, keeper_prompt, of_calls, talk_to_read,
    worker_prompt,
};
use crate::leftovers::end_leftovers;
use crate::notices::{Notices, Notify};
use crate::records::Records;
use crate::services::Service;
use crate::versions::Versions;

/// Without new output for this long, a worker is a reason to wake the keeper. PROPOSED.
const SILENT: StdDuration = StdDuration::from_secs(45 * 60);
/// The same for one whose tool only says that it tries again. PROPOSED.
const RETRYING: StdDuration = StdDuration::from_secs(15 * 60);
/// How long a keeper may be silent. PROPOSED.
const TOO_LONG: StdDuration = StdDuration::from_secs(2 * 3600);
/// A longer time between two passes means that the computer slept: nobody was silent then.
pub(crate) const SLEPT: StdDuration = StdDuration::from_secs(120);
/// A keeper that has run this long serves, unless its tool only tries again. One that fails at once,
/// again and again, does not.
/// PROPOSED.
const SERVES: StdDuration = StdDuration::from_secs(60);
/// How often the limits are read of an account that is at work and whose vendor would bill what comes
/// after the plan. PROPOSED.
const READ_AGAIN: TimeDelta = TimeDelta::minutes(2);
/// A reading that took longer than this brings nothing any more: the tool has half a minute.
const ANSWERS: TimeDelta = TimeDelta::seconds(40);
/// Below this many free bytes nothing starts. PROPOSED.
pub const DISK_LEFT: u64 = 1_000_000_000;
pub(crate) const STOP_GRACE: StdDuration = StdDuration::from_secs(1);
/// The reason of the one wake that nothing asked for.
const NOTHING_PLANNED: &str = "no task or call is open and nothing is planned";
/// In the folder of the keeper: the goal as it stands while the owner and the keeper work it out.
pub const GOAL_FILE: &str = "goal.md";
/// In the home of a goal while the keeper waits for the owner to write.
pub const OWNERS_TURN: &str = "owners-turn";
/// The ending of the folder of a task while it is removed.
const GONE: &str = "gone";
/// In the folder of a session: the notes before each of the words that it heard in a talk.
const HEARD: &str = "heard";
/// What a keeper hears that starts while the owner waits for the end of the work.
const ABOUT_FINISHING: &str = ".\nThe owner lets what is at work end, and then the goal stops. Until they let it go on, no worker starts for a task that you give, and you can start no call. Answer them, and end";
const WROTE: &str = "the owner wrote";
/// What the next keeper hears of an owner who went back in the talk.
const WENT_BACK: &str =
    "the owner went back to an earlier point of the talk and goes on from there \
    in other words: what was said after it is gone, and your notes are as they were then. The \
    workers and calls started since go on, and versions, instruments and what you gave are still \
    there: look, and stop what no longer fits";
/// Why a call was cut off.
const WAS_STOPPED: &str = "hx was stopped";
pub(crate) const BROKE_OFF: &str = "hx broke off";
/// The most calls that one reason names.
const NAMED: usize = 10;

pub struct KeeperConfig {
    /// The folder of hx.
    pub root: PathBuf,
    pub work: PathBuf,
    pub project: PathBuf,
    pub tools: Arc<dyn Tools>,
    /// `hx-ask-goal`.
    pub ask_program: PathBuf,
    pub notify: Box<dyn Notify>,
}

pub(crate) struct KeeperLoop {
    pub(crate) config: KeeperConfig,
    pub(crate) versions: Versions,
    pub(crate) live: BTreeMap<String, Live>,
    /// The calls that run, and who waits for the end of one.
    pub(crate) calls: Vec<Running>,
    pub(crate) waits: Vec<Waiting>,
    /// By the name of the instrument.
    pub(crate) services: BTreeMap<String, Service>,
    /// By the account: how its limits are read while it is at work.
    readings: BTreeMap<String, Readings>,
    /// Whether the disk has room for something new.
    pub(crate) has_room: bool,
    /// The owner lets what is at work end, and then the goal stops: nothing new starts.
    pub(crate) is_finishing: bool,
    /// The last message of the owner that the running keeper was given: an answer to it brings only
    /// newer ones.
    pub(crate) told: Option<String>,
    /// To where the keeper was taken back, until the next one starts.
    back_at: Option<WentBack>,
    /// The last `/start` or `/goal` before which nothing is at work any more.
    turned_at: Option<DateTime<Utc>>,
    /// A call from before that still runs, and may work in the folder of a task that is stopped.
    has_old_calls: bool,
    /// The tasks that `/goal` stopped and in whose folder is something that no version has.
    has_more: BTreeSet<String>,
    awake: Awake,
    pub(crate) notices: Notices,
    last_pass: Option<StdDuration>,
    /// The goal is closed, and what it no longer needs is gone.
    is_cleared: bool,
}

pub(crate) struct Live {
    pub(crate) session: Session,
    /// As it was when the session was started.
    account: Account,
    /// Who was picked as the keeper then.
    who: Option<String>,
    adapter: Box<dyn Adapter>,
    handle: SessionHandle,
    /// Its own work folder, which holds `ask`, `outbox/` and `inbox/`.
    pub(crate) folder: PathBuf,
    lines: Lines,
    began_at: StdDuration,
    /// When it last wrote more than that it tries again.
    spoke_at: StdDuration,
    /// Its last line, if that only said that it tries again.
    pub(crate) retry: Option<Retry>,
    /// The first and the last time that it said so since it spoke.
    retried: Option<(StdDuration, StdDuration)>,
    /// The keeper has heard that nothing comes from it.
    silence_said: bool,
    /// The requests whose answers told something to its end, and the ids of that.
    pub(crate) shown: Vec<(String, Vec<String>)>,
}

#[derive(Default)]
struct Readings {
    /// When the owner signed in there: another account can have the number since.
    of: Option<DateTime<Utc>>,
    /// When the last one began, by the date and by the clock that never goes back.
    began: Option<(DateTime<Utc>, StdDuration)>,
    /// The last one on record, and how many have begun since.
    known: Option<DateTime<Utc>>,
    in_vain: usize,
}

impl Readings {
    /// How long ago the last one began, by the clock that says more: one of them can stand still while
    /// the computer sleeps, and the other can be set.
    fn age(&self, now: DateTime<Utc>, mono: StdDuration) -> Option<TimeDelta> {
        let (at, began) = self.began?;
        let awake = TimeDelta::from_std(mono.saturating_sub(began)).unwrap_or(TimeDelta::MAX);
        Some(awake.max(now - at))
    }
}

/// What ended a session.
pub(crate) enum Over {
    Itself,
    Hx(SessionEnd),
    /// hx, before or because usage beyond the plan is billed, and why. It counts as a limit.
    Plan(String),
    /// The keeper, and its reason: only then the task does not go on.
    Keeper(String),
}

/// `pid.json` beside what was started: what a later supervisor may stop.
#[derive(Serialize, Deserialize)]
struct Leader {
    group: u32,
    /// When it started, as the system says it: a number alone may belong to somebody else by then.
    started: Option<String>,
}

impl Engine {
    /// Takes up a goal, after a crash too: no session is taken over, and no work is lost.
    pub fn with_keeper(mut self, config: KeeperConfig) -> Result<Self> {
        let mut keeper = KeeperLoop {
            versions: Versions::open(self.records.home_dir()),
            config,
            live: BTreeMap::new(),
            calls: Vec::new(),
            waits: Vec::new(),
            services: BTreeMap::new(),
            readings: BTreeMap::new(),
            has_room: true,
            is_finishing: false,
            told: None,
            back_at: None,
            turned_at: None,
            has_old_calls: false,
            has_more: BTreeSet::new(),
            awake: Awake::default(),
            notices: Notices::default(),
            last_pass: None,
            is_cleared: false,
        };
        keeper.recover(&mut self.records, self.clock.now())?;
        self.keeper = Some(keeper);
        Ok(self)
    }

    pub(crate) fn tick_keeper(&mut self, now: DateTime<Utc>, now_mono: StdDuration) -> Result<()> {
        let Some(keeper) = self.keeper.as_mut() else {
            return Ok(());
        };
        if !is_open(self.records.ledger(), GOAL)? {
            if !keeper.is_cleared {
                keeper.stop_all(&mut self.records, WAS_STOPPED, now);
                keeper.clear_all(&mut self.records)?;
                keeper.is_cleared = true;
            }
            return Ok(());
        }
        keeper.has_room = self.has_room;
        keeper.is_finishing = self.records.home_dir().join(FINISH).exists();
        keeper.end_what_was_before(&mut self.records, now)?;
        keeper.go_back(&mut self.records, now)?;
        keeper.answer_requests(&mut self.records, now)?;
        keeper.answer_owner_waits(&mut self.records, now)?;
        keeper.collect_ended(&mut self.records, now)?;
        keeper.end_taken_away(&mut self.records, now)?;
        keeper.watch_silence(&mut self.records, now, now_mono)?;
        keeper.stay_in_plan(&mut self.records, now, now_mono)?;
        keeper.see_to_calls(&mut self.records, now)?;
        keeper.ask_who_is_back(now)?;
        let mut is_wanted = false;
        if self.has_room {
            is_wanted = keeper.start_keeper(&mut self.records, now, now_mono)?;
            keeper.start_workers(&mut self.records, now, now_mono)?;
        }
        let is_needed = is_wanted || keeper.has_work(self.records.ledger(), now)?;
        match is_needed {
            true => keeper.awake.hold(now_mono),
            false => keeper.awake.let_go(),
        }
        keeper.show_turn(&self.records);
        let home = self.records.home_dir();
        keeper.notices.pass(&keeper.config, home, now_mono);
        Ok(())
    }

    /// The owner stops the keeper. The workers and the calls go on.
    pub fn interrupt_keeper(&mut self, now: DateTime<Utc>) -> Result<()> {
        match self.keeper.as_mut() {
            Some(keeper) => keeper.end_keeper(&mut self.records, SessionEnd::Interrupted, now),
            None => Ok(()),
        }
    }

    /// Runs in every pass, also in one of a goal that is stopped: a service takes time to end.
    pub(crate) fn tick_services(
        &mut self,
        now: DateTime<Utc>,
        now_mono: StdDuration,
    ) -> Result<()> {
        let Some(keeper) = self.keeper.as_mut() else {
            return Ok(());
        };
        let goes_on = !self.stopped && is_open(self.records.ledger(), GOAL)?;
        keeper.see_to_services(&mut self.records, goes_on, now, now_mono)
    }

    /// Ends every session and every call. The services end in the passes that follow.
    pub(crate) fn stop_sessions(&mut self) -> bool {
        self.stop_agents(WAS_STOPPED)
    }

    fn stop_agents(&mut self, why: &str) -> bool {
        let now = self.clock.now();
        match self.keeper.as_mut() {
            Some(keeper) => keeper.stop_all(&mut self.records, why, now),
            None => true,
        }
    }

    /// Whether the owner waits for the end of what was at work, and it has come.
    pub(crate) fn has_finished(&self) -> Result<bool> {
        let Some(keeper) = self.keeper.as_ref().filter(|k| k.is_finishing) else {
            return Ok(false);
        };
        let is_quiet = keeper.live.is_empty() && keeper.calls.is_empty();
        Ok(is_quiet && is_open(self.records.ledger(), GOAL)?)
    }

    /// Whether it keeps the computer awake.
    pub fn keeps_awake(&self) -> bool {
        self.keeper.as_ref().is_some_and(|k| k.awake.is_held())
    }

    /// Whether the goal is stopped or closed, and no session, call or service is left.
    pub fn nothing_left_to_do(&self) -> bool {
        let Some(keeper) = &self.keeper else {
            return true;
        };
        let is_open = is_open(self.records.ledger(), GOAL).unwrap_or(false);
        let is_quiet = keeper.live.is_empty() && keeper.calls.is_empty();
        is_quiet && keeper.services.is_empty() && (self.stopped || !is_open)
    }
}

/// Runs until nothing is left to do. Whatever ends it, no agent and no program goes on without it.
pub fn run_goal(engine: &mut Engine, stop: &AtomicBool) -> Result<()> {
    let done = engine.run(stop);
    if let Some(keeper) = &mut engine.keeper {
        keeper.end_services();
    }
    engine.stop_agents(match done {
        Ok(()) => WAS_STOPPED,
        Err(_) => BROKE_OFF,
    });
    done
}

impl KeeperLoop {
    /// Ends what an earlier supervisor left behind.
    fn recover(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        self.recover_calls(records, now)?;
        self.recover_services(records);
        for gone in entries(&self.config.work) {
            if gone.extension() == Some(GONE.as_ref()) {
                let _ = remove(&gone);
            }
        }
        if is_draft(records.ledger())? {
            stop_tasks(records.ledger_mut())?;
        }
        let course = Course::of(records.ledger())?;
        // While it waited for the owner it had dealt with all that they had said up to then.
        let turn = fs::read_to_string(records.home_dir().join(OWNERS_TURN));
        let said = messages(records.ledger())?;
        let heard = turn
            .ok()
            .and_then(|last| said.iter().position(|m| m.id == last));
        let heard = heard.map_or(Vec::new(), |last| of_owner(&said[..=last]));
        // A session that was started just before a crash is not in the ledger yet.
        end_leftover(&self.session_dir(records, &next_id(records.ledger(), "w")?));
        let all = sessions(records.ledger())?;
        for mut session in all.into_iter().filter(|s| s.state == SessionState::Started) {
            end_leftover(&self.session_dir(records, &session.id));
            session.state = SessionState::Ended;
            session.end = Some(SessionEnd::Lost);
            // One that works waits for nobody: that sign was of the one before it.
            if session.role == Role::Keeper && !course.is_work(session.started_at) {
                session.seen.clone_from(&heard);
            }
            let raw = self.record_of(records, &session.id).map(fs::read);
            if let (Some(Ok(raw)), Some((vendor, _))) = (raw, place(&session.account)) {
                let mut seen = Activity::new(VENDORS[vendor]);
                let raw = String::from_utf8_lossy(&raw);
                raw.lines().for_each(|line| seen.take(line));
                note_who_answered(&mut session, &seen.models);
            }
            if let Some(task) = &session.task {
                self.end_rest(&self.config.work.join(task));
                session.words = self.keep(records, task, None).err().map(|e| not_kept(&e));
            }
            record(records, "session.changed", &session)?;
        }
        for task in tasks(records.ledger())? {
            if task.state == TaskState::Running {
                self.put_back(records, task)?;
            }
        }
        self.show_turn(records);
        Ok(())
    }

    fn end_keeper(
        &mut self,
        records: &mut Records,
        end: SessionEnd,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let keeper = self.live.values().find(|l| l.session.role == Role::Keeper);
        if let Some(id) = keeper.map(|l| l.session.id.clone()) {
            self.end_session(records, &id, Over::Hx(end), now)?;
        }
        Ok(())
    }

    /// The keeper that talked about a draft ends when the owner has started it: the work has one of its
    /// own. When they open the goal again, the keeper ends and the workers too, and what these have
    /// done is kept. The calls go on: a measurement can be slow and scarce.
    fn end_what_was_before(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        let since = Course::of(records.ledger())?.since();
        let is_done = self.turned_at == Some(since);
        if is_done && !self.has_old_calls {
            return Ok(());
        }
        let is_old = |c: &Call| c.end.is_none() && c.started_at < since;
        self.has_old_calls = calls(records.ledger())?.iter().any(is_old);
        if is_done {
            if !self.has_old_calls {
                self.clear_stopped(records)?;
            }
            return Ok(());
        }
        let is_old = |s: &Session| s.state == SessionState::Started && s.started_at < since;
        let old = sessions(records.ledger())?.into_iter().filter(is_old);
        let old: BTreeSet<String> = old.map(|s| s.id).collect();
        self.stop_at_once(|id| old.contains(id));
        for id in &old {
            self.end_session(records, id, Over::Hx(SessionEnd::Stopped), now)?;
        }
        self.clear_stopped(records)?;
        self.turned_at = Some(since);
        Ok(())
    }

    /// Keeps what is in the folders of the tasks that `/goal` stopped, also of one that waited for an
    /// account. A folder stays while a call may work in it, and when it has more than the version: the
    /// owner did not say that this can go.
    fn clear_stopped(&mut self, records: &mut Records) -> Result<()> {
        self.has_more.clear();
        for task in tasks(records.ledger())? {
            let is_there = || fs::symlink_metadata(self.config.work.join(&task.id)).is_ok();
            if task.why.as_deref() != Some(FOR_THE_GOAL) || !is_there() {
                continue;
            }
            let (mut has_more, has_old_calls) = (false, self.has_old_calls);
            self.clear_if(records, &task.id, |kept| {
                has_more = !kept.left_out.is_empty();
                !has_more && !has_old_calls
            });
            if has_more {
                self.has_more.insert(task.id);
            }
        }
        Ok(())
    }

    /// A keeper that waits for the owner makes room for another one that was picked since it began, and
    /// leaves an account that is off. Its notes are written, and the next one starts when they write.
    pub(crate) fn end_replaced(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        let mut live = self.live.values();
        let Some(keeper) = live.find(|l| self.waits_for_owner(&l.session.id)) else {
            return Ok(());
        };
        let tools = &self.config.tools;
        let who = who_is_next(Some(&keeper.session), tools.keeper_choice()?.as_ref());
        let is_on = |a: &Account| a.id == keeper.session.account;
        if who != keeper.who || !tools.accounts()?.iter().any(is_on) {
            self.end_keeper(records, SessionEnd::Stopped, now)?;
        }
        Ok(())
    }

    /// Shows the window whether the keeper waits for the owner, and a later engine up to which of their
    /// words it has heard them. A sign that cannot be written costs only a word there.
    fn show_turn(&self, records: &Records) {
        let sign = records.home_dir().join(OWNERS_TURN);
        let mut live = self.live.keys();
        let Some(keeper) = live.find(|id| self.waits_for_owner(id)) else {
            let _ = remove(&sign);
            return;
        };
        let all = messages(records.ledger()).unwrap_or_default();
        let heard = last_of_owner(&all[..self.heard_until(keeper, &all)]).unwrap_or_default();
        if fs::read_to_string(&sign).ok().as_ref() != Some(&heard) {
            let _ = fs::write(sign, heard);
        }
    }

    /// When the owner has gone back in the talk, the keeper goes back too: the one at work ends, and
    /// its notes are again as they were. The workers go on, and all that was made stays.
    fn go_back(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        let last = last_keeper(records.ledger())?;
        let since = last.map_or(DateTime::UNIX_EPOCH, |s| s.started_at);
        let to = went_back(records.ledger(), since)?;
        if to.is_none() || to == self.back_at {
            self.back_at = to;
            return Ok(());
        }
        let Some(back) = to else { return Ok(()) };
        self.end_keeper(records, SessionEnd::Stopped, now)?;
        // The owner may have typed `/start` or `/goal` since.
        let course = Course::of(records.ledger())?;
        let (since, is_draft) = (course.since_of(back.at), !course.is_work(back.at));
        // The first one that heard what is taken back. Nobody goes back to before the start.
        let heard =
            |s: &Session| s.role == Role::Keeper && s.started_at >= since && has_heard(s, &back);
        let all = sessions(records.ledger())?.into_iter().filter(heard);
        let mut kept = all.filter_map(|s| {
            let dir = self.session_dir(records, &s.id);
            if !is_draft || s.started_at >= back.at {
                return Some(dir.join("notes"));
            }
            // In a talk one keeper hears many words, and its notes are kept before each. One that did
            // not hear these has written nothing because of them.
            let words = entries(&dir.join(HEARD)).into_iter();
            let words = words.filter_map(|p| Some((p.file_name()?.to_str()?.parse().ok()?, p)));
            let words = words.filter(|(at, _): &(i64, _)| *at >= back.at.timestamp_micros());
            words.min().map(|(_, kept)| kept)
        });
        if let Some(kept) = kept.find(|kept| kept.is_dir()) {
            let own = self.keeper_dir();
            // The goal that stands there since is not of that talk.
            let is_other = since < course.since();
            let goal = is_other.then(|| fs::read(own.join(GOAL_FILE)).ok());
            for name in ["notes.md", "notes", GOAL_FILE] {
                remove(&own.join(name))?;
            }
            copy_folder(&kept, &own, Path::new(""))?;
            if let Some(goal) = goal {
                remove(&own.join(GOAL_FILE))?;
                goal.map_or(Ok(()), |goal| fs::write(own.join(GOAL_FILE), goal))?;
            }
        }
        self.back_at = to;
        Ok(())
    }

    /// Keeps the notes as they are before the keeper hears what was said then.
    pub(crate) fn keep_notes_before(&self, records: &Records, session: &str, at: DateTime<Utc>) {
        let dir = self.session_dir(records, session).join(HEARD);
        let kept = dir.join(at.timestamp_micros().to_string());
        // Notes that cannot be copied hold up nobody. The ones before are too old then, and not wrong.
        if !kept.exists() && self.keep_notes(&kept).is_err() {
            let _ = remove(&kept);
        }
    }

    /// Keeps the notes as this keeper finds them, for an owner who goes back to before it, and the goal
    /// as it stood while they worked it out.
    fn keep_notes(&self, kept: &Path) -> Result<()> {
        let own = self.keeper_dir();
        fresh_dir(kept)?;
        fs::copy(own.join("notes.md"), kept.join("notes.md"))?;
        if own.join(GOAL_FILE).is_file() {
            fs::copy(own.join(GOAL_FILE), kept.join(GOAL_FILE))?;
        }
        if own.join("notes").is_dir() {
            fs::create_dir(kept.join("notes"))?;
            copy_folder(&own.join("notes"), &kept.join("notes"), Path::new(""))?;
        }
        Ok(())
    }

    fn answer_requests(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        for session in self.live.keys().cloned().collect::<Vec<_>>() {
            // An answer to another session may have ended this one.
            let Some(live) = self.live.get(&session) else {
                continue;
            };
            let folder = live.folder.clone();
            for request in ask::take_requests(&folder) {
                let done = self.answer(records, &session, &request.id, request.ask, now);
                if let Some(done) = done.transpose() {
                    self.reply(records, &session, request.id, done, false)?;
                }
            }
        }
        Ok(())
    }

    fn collect_ended(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        let mut ended = Vec::new();
        for (id, live) in &mut self.live {
            if live.adapter.try_wait(&mut live.handle).unwrap_or(true) {
                ended.push(id.clone());
            }
        }
        for id in ended {
            self.end_session(records, &id, Over::Itself, now)?;
        }
        Ok(())
    }

    /// Ends what runs on an account that the owner took away at once. A task goes on elsewhere.
    fn end_taken_away(&mut self, records: &mut Records, now: DateTime<Utc>) -> Result<()> {
        for account in self.config.tools.to_stop()? {
            for id in self.on_account(&account) {
                self.end_session(records, &id, Over::Hx(SessionEnd::Stopped), now)?;
            }
        }
        Ok(())
    }

    /// The sessions that run on an account.
    fn on_account(&self, account: &str) -> Vec<String> {
        let on_it = self.live.values().map(|l| &l.session);
        let on_it = on_it.filter(|s| s.account == account);
        on_it.map(|s| s.id.clone()).collect()
    }

    /// Ends what runs on an account before its vendor bills what comes after the plan, and reads the
    /// limits of what is at work again and again: more often when paid usage is on, and else because it
    /// can be switched on meanwhile. The tool may take half a minute: hx goes on. An account that is off
    /// can still be at work.
    fn stay_in_plan(
        &mut self,
        records: &mut Records,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        for mut account in self.config.tools.all()? {
            // Antigravity does not say whether it bills.
            let is_silent = account.vendor == ProviderKind::Agy;
            if is_silent || self.on_account(&account.id).is_empty() {
                continue;
            }
            let last = self.readings.entry(account.id.clone()).or_default();
            if last.of != account.signed_in_at {
                let of = account.signed_in_at;
                *last = Readings {
                    of,
                    ..Readings::default()
                };
            }
            if last.known != account.limits.read_at {
                (last.known, last.in_vain) = (account.limits.read_at, 0);
            }
            let age = last.age(now, mono);
            // The number is too old. One reading can fail because the computer has just woken up.
            if account.is_unread(now) && last.in_vain >= 2 && age.is_none_or(|age| age >= ANSWERS) {
                note_no_answer(&mut account, now);
                // A record that cannot be written saves no session.
                let noted = &mut |a: &mut Account| note_no_answer(a, now);
                let _ = self.config.tools.change(&account.id, noted);
            }
            let every = match account.limits.is_paid {
                true => READ_AGAIN,
                false => REST,
            };
            let is_asked_for = account.limits.read_at.is_none() && last.in_vain == 0;
            let is_due = is_asked_for || age.is_none_or(|age| age >= every);

            let on_it = self.live.values().map(|l| &l.session);
            let on_it = on_it.filter(|s| s.account == account.id);
            let over = on_it.filter_map(|s| {
                let model = s.model.as_deref().unwrap_or("");
                let why = account.beyond_plan(model, now)?.why;
                Some((s.id.clone(), why))
            });
            let over = over.collect();
            self.end_before_billed(records, over, now)?;
            if is_due && account.is_older(every, now) && !self.on_account(&account.id).is_empty() {
                self.read_again(account, now, mono);
            }
        }
        Ok(())
    }

    /// Ends these sessions, each for its reason. They stop at the same time, because one can take ten
    /// seconds to, and the others would go on meanwhile.
    fn end_before_billed(
        &mut self,
        records: &mut Records,
        over: BTreeMap<String, String>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.stop_at_once(|id| over.contains_key(id));
        for (id, why) in over {
            self.end_session(records, &id, Over::Plan(why), now)?;
        }
        Ok(())
    }

    /// Stops the tools of these sessions. Each still has to be ended.
    fn stop_at_once(&mut self, is_meant: impl Fn(&str) -> bool) {
        std::thread::scope(|all| {
            for (_, live) in self.live.iter_mut().filter(|(id, _)| is_meant(id)) {
                all.spawn(|| live.adapter.stop(&mut live.handle));
            }
        });
    }

    fn read_again(&mut self, account: Account, now: DateTime<Utc>, mono: StdDuration) {
        let last = self.readings.entry(account.id.clone()).or_default();
        last.began = Some((now, mono));
        last.in_vain += 1;
        let tools = self.config.tools.clone();
        std::thread::spawn(move || {
            let began = Instant::now();
            let answer = tools.adapter(&account, None).and_then(|a| a.probe_quota());
            let is_new = ANSWERS.to_std().is_ok_and(|most| began.elapsed() < most);
            // What cannot be read or noted is read again.
            if let Some(answer) = answer.ok().filter(|_| is_new) {
                let _ = tools.change_of(&account, &mut |a| note_limits(a, &answer, now));
            }
        });
    }

    /// Ends one session: its processes, its work, its account and its records, in this order. `true`
    /// when nothing of it runs any more.
    pub(crate) fn end_session(
        &mut self,
        records: &mut Records,
        id: &str,
        over: Over,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        // One that waits for the owner has dealt with all that they said, whatever ends it.
        let mut heard = Vec::new();
        if self.waits_for_owner(id) {
            let all = messages(records.ledger())?;
            heard = of_owner(&all[..self.heard_until(id, &all)]);
        }
        let Some(mut live) = self.live.remove(id) else {
            return Ok(true);
        };
        if !matches!(over, Over::Itself) {
            let _ = live.adapter.stop(&mut live.handle);
        }
        // What the session started goes with it: it could still write in the folder that is kept.
        let gone = stop_process_group(live.handle.pgid, STOP_GRACE);
        if live.session.task.is_some() {
            self.end_rest(&live.folder);
        }
        // Nobody hears an answer any more, also not to what it still waits for.
        self.waits.retain(|w| w.session != id);
        let shown = std::mem::take(&mut live.shown).into_iter();
        let shown = shown.filter(|(request, _)| ask::was_printed(&live.folder, request));
        let was_told: BTreeSet<String> = shown.flat_map(|(_, ids)| ids).collect();
        let _ = ask::fresh_box(&live.folder);
        let parsed = live.adapter.events(&live.handle).unwrap_or_default();

        let mut session = live.session;
        note_who_answered(&mut session, &parsed.models);
        let mut words = Vec::new();
        let mut resets_at = None;
        let mut answer = None;
        let end = match &over {
            Over::Itself => {
                let stderr = fs::read(&live.handle.raw_stderr).unwrap_or_default();
                let stderr = String::from_utf8_lossy(&stderr);
                let (exit, signal) = (live.handle.exit_code, live.handle.signal);
                let (end, until, said) = how_it_ended(&parsed, &stderr, exit, signal);
                (resets_at, words) = (until, said.into_iter().collect());
                answer = live.adapter.probe_quota().ok();
                end
            }
            Over::Hx(end) => *end,
            Over::Plan(why) => {
                words.push(why.clone());
                SessionEnd::Limit
            }
            Over::Keeper(_) => SessionEnd::Stopped,
        };
        // What it said last, when it ended before the next pass.
        let (mut billing, vendor) = (Vec::new(), vendor_of(&session));
        live.lines.read(&live.handle.raw_stdout, |line| {
            let line = serde_json::from_str(line).unwrap_or_default();
            billing.extend(vendor.and_then(|vendor| Billing::of(vendor, &line, now)));
        });
        let mut seen = parsed.quota_samples.clone();
        seen.extend(answer.clone().unwrap_or_default());
        let tools = &self.config.tools;
        let billed = tools.change(&session.account, &mut |account| {
            for said in &billing {
                note_billing(account, session.model.as_deref().unwrap_or(""), said, now);
            }
        });
        // The answer came after all that the session said.
        let noted = tools.change_of(&live.account, &mut |account| {
            if let Some(answer) = &answer {
                note_limits(account, answer, now);
            }
            let closes = what_it_closes(&session, end);
            // The plan is not used up: how long the account is closed is noted already.
            let end = match over {
                Over::Plan(_) => SessionEnd::Stopped,
                _ => end,
            };
            after(account, &closes, end, resets_at, &seen, now);
        });
        if let Err(e) = billed.and(noted) {
            words.push(format!("the limits of its account could not be saved: {e}"));
        }
        let said = last_words(&parsed);
        let mut is_kept = true;
        if let Some(task) = &session.task {
            let failed = self.keep(records, task, said.as_deref()).err();
            is_kept = failed.is_none();
            words.extend(failed.map(|e| not_kept(&e)));
        }

        session.state = SessionState::Ended;
        session.end = Some(end);
        session.words = (!words.is_empty()).then(|| words.join("; "));
        session.seen = heard;
        if session.role == Role::Keeper && end == SessionEnd::Ended {
            session.seen = was_told.into_iter().collect();
            self.notices.lacks_nobody();
        }
        record(records, "session.changed", &session)?;
        match &session.task {
            Some(id) => {
                let mut task = find_task(records.ledger(), id)?;
                task.said = said.or(task.said);
                let is_over = if let Over::Keeper(why) = over {
                    task.state = TaskState::Stopped;
                    task.why = Some(why);
                    record(records, "task.changed", &task)?;
                    true
                } else {
                    self.put_back(records, task)?
                };
                if is_over && is_kept {
                    let _ = remove_whole(&live.folder);
                }
            }
            // What this keeper was told and did not finish with, the next one is told again.
            None if end != SessionEnd::Ended => {
                self.live.values_mut().for_each(|l| l.silence_said = false);
            }
            None => {}
        }
        Ok(gone)
    }

    /// Writes what becomes of a task whose session has ended. It is over when the worker ended by
    /// itself, or when two sessions in a row failed: a third would fail too. One that was stopped stays
    /// so, and [`Self::clear_stopped`] sees to its folder. `true` when that can go.
    fn put_back(&self, records: &mut Records, mut task: Task) -> Result<bool> {
        if task.state == TaskState::Stopped {
            record(records, "task.changed", &task)?;
            return Ok(false);
        }
        let mut last = sessions(records.ledger())?;
        last.retain(|s| s.task.as_ref() == Some(&task.id));
        let ends: Vec<_> = last.iter().rev().filter_map(|s| s.end).take(2).collect();
        let has_ended = ends.first() == Some(&SessionEnd::Ended);
        let is_over = has_ended || ends == [SessionEnd::Failed; 2];
        if is_over {
            task.state = TaskState::Ended;
            task.why = last.pop().and_then(|s| s.words);
        } else {
            task.state = TaskState::Open;
        }
        record(records, "task.changed", &task)?;
        Ok(is_over)
    }

    /// Keeps the present state of a worker's folder as the next version of its task, or finds that
    /// the last one is the same. `said` are the last words of the worker.
    pub(crate) fn keep(
        &self,
        records: &mut Records,
        task: &str,
        said: Option<&str>,
    ) -> Result<Version> {
        let folder = self.config.work.join(task).join("project");
        let task = find_task(records.ledger(), task)?;
        let mut mine = versions(records.ledger())?;
        mine.retain(|v| v.task == task.id);
        let id = format!("{}.{}", task.id, mine.len() + 1);
        let last = mine.pop();
        let words = said.or(task.said.as_deref()).unwrap_or(&task.text);
        let before = last.as_ref().map(|v| v.id.as_str());
        let kept = self
            .versions
            .keep(&folder, &task.from, before, &id, words)?;
        if let Some(last) = last.filter(|v| v.commit == kept.commit) {
            let left_out = kept.left_out;
            return Ok(Version { left_out, ..last });
        }
        let version = Version {
            id,
            task: task.id,
            from: Some(task.from),
            commit: kept.commit,
            left_out: kept.left_out,
            at: DateTime::UNIX_EPOCH,
        };
        record(records, "version.kept", &version)?;
        Ok(version)
    }

    /// Removes the folder of a task that does not go on, unless keeping it failed.
    pub(crate) fn clear(&self, records: &mut Records, task: &str) {
        self.clear_if(records, task, |_| true);
    }

    /// The same, if it can go once this version is kept.
    fn clear_if(&self, records: &mut Records, task: &str, can_go: impl FnOnce(&Version) -> bool) {
        let folder = self.config.work.join(task);
        let is_empty = fs::symlink_metadata(folder.join("project")).is_err();
        if is_empty || self.keep(records, task, None).is_ok_and(|v| can_go(&v)) {
            let _ = remove_whole(&folder);
        }
    }

    /// The same for the whole goal, when it is closed. The keeper's notes and instruments stay.
    fn clear_all(&self, records: &mut Records) -> Result<()> {
        for task in tasks(records.ledger())? {
            if task.state != TaskState::Ended {
                self.clear(records, &task.id);
            }
        }
        remove(&self.keeper_dir().join("project"))
    }

    /// Whether something goes on or comes, even when nobody writes. A page alone does not count.
    fn has_work(&self, l: &Ledger, now: DateTime<Utc>) -> Result<bool> {
        let serves = |(name, service): (&String, &Service)| name != PAGE && service.is_kept_up();
        // While one waits for the owner nothing goes on.
        let is_busy = self.live.keys().any(|id| !self.waits_for_owner(id));
        let is_at_work = is_busy || self.services.iter().any(serves);
        // Once that time has come it is a reason for a keeper.
        let waits = |last: Session| last.wake_at.is_some_and(|at| at > now);
        let all = self.config.tools.accounts()?;
        let is_waited_for =
            last_whole_wake(l)?.is_some_and(waits) && !is_held(l, last_keeper(l)?.as_ref())?;
        Ok(is_at_work || is_work_open(l, &all)? || is_waited_for)
    }

    /// A session can say "signed out" only because the computer slept or had no connection. So the
    /// tool is asked again after a rest, one in each pass: it can take half a minute.
    fn ask_who_is_back(&self, now: DateTime<Utc>) -> Result<()> {
        let tools = &self.config.tools;
        let all = tools.accounts()?;
        if let Some(account) = all.iter().find(|a| a.may_be_back(now)) {
            let is_back = tools.is_signed_in(account).unwrap_or(false);
            tools.change(&account.id, &mut |a| a.note_sign_in(is_back, now))?;
        }
        Ok(())
    }

    fn watch_silence(
        &mut self,
        records: &mut Records,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        let last = self.last_pass.replace(mono);
        let slept = last.is_some_and(|last| mono.saturating_sub(last) > SLEPT);
        let mut billing = Vec::new();
        for live in self.live.values_mut() {
            let (mut spoke, mut retries) = (false, false);
            let vendor = vendor_of(&live.session);
            live.lines.read(&live.handle.raw_stdout, |line| {
                let line = serde_json::from_str(line).unwrap_or_default();
                live.retry = vendor.and_then(|vendor| Retry::of(vendor, &line));
                retries = live.retry.is_some();
                spoke |= !retries;
                let said = vendor.and_then(|vendor| Billing::of(vendor, &line, now));
                billing.extend(said.map(|said| (live.session.clone(), said)));
            });
            if spoke {
                live.silence_said = false;
            }
            let waits = self.waits.iter().any(|w| w.session == live.session.id);
            if slept || waits || spoke {
                live.spoke_at = mono;
                live.retried = None;
            }
            if retries {
                let since = live.retried.map_or(mono, |(since, _)| since);
                live.retried = Some((since, mono));
            }
        }
        let mut over = BTreeMap::new();
        for (session, said) in billing {
            let (mut has_to_end, model) = (false, session.model.as_deref().unwrap_or(""));
            self.config.tools.change(&session.account, &mut |account| {
                has_to_end = note_billing(account, model, &said, now);
            })?;
            if has_to_end {
                let why = if said.is_used { BILLED } else { STOPPED_EARLY };
                over.insert(session.id, why.to_string());
            }
        }
        self.end_before_billed(records, over, now)?;
        // A silent worker holds up nobody, and the keeper is told of it.
        let is_stuck = |l: &&Live| l.session.role == Role::Keeper && l.is_silent(mono, TOO_LONG);
        let stuck = self.live.values().find(is_stuck);
        if let Some(id) = stuck.map(|l| l.session.id.clone()) {
            self.end_session(records, &id, Over::Hx(SessionEnd::Silent), now)?;
        }
        Ok(())
    }

    /// `true` when there is a reason for a keeper, even if none could be started: the computer stays
    /// awake for it.
    fn start_keeper(
        &mut self,
        records: &mut Records,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<bool> {
        let mut live = self.live.values();
        if let Some(keeper) = live.find(|l| l.session.role == Role::Keeper) {
            let has_run = mono.saturating_sub(keeper.began_at);
            match (keeper.retried, &keeper.retry) {
                // Nobody serves while its tool gets no answer. After the last try it may think.
                (Some((since, last)), _) => self.notices.has_lacked(last - since),
                (None, None) if has_run >= SERVES => self.notices.lacks_nobody(),
                _ => {}
            }
            return Ok(false);
        }
        let silent = self.live.values().filter(|l| !l.silence_said);
        let silent: Vec<String> = silent
            .filter_map(|l| Some(format!("{} {}", l.session.task.as_ref()?, l.silence(mono)?)))
            .collect();
        let all = self.config.tools.accounts()?;
        let Some(why) = wake_reason(records.ledger(), &all, &silent, now)? else {
            self.notices.lacks_nobody();
            return Ok(false);
        };
        // The owner is answered all the same. What else happened is told when they go on.
        let is_by_owner = |part: &str| [WROTE, WENT_BACK].contains(&part);
        if self.is_finishing && !why.split("; ").any(is_by_owner) {
            return Ok(false);
        }
        let choice = self.config.tools.keeper_choice()?;
        let before = last_keeper(records.ledger())?;
        let who = who_is_next(before.as_ref(), choice.as_ref());
        let (named, named_at) = before.map_or((None, None), |s| (s.next_keeper, s.named_at));
        let want = who.as_deref().and_then(Want::read);
        // Nobody answers in the place of the one that was picked: the window says that it is out. When
        // only the owner can change that, they are told first: a computer that sleeps tells nobody, and
        // asks no tool whether it is signed in after all.
        let Some(account) = self.take_account(want.as_ref(), now)? else {
            self.notices.lacks_keeper();
            let comes = want.is_none_or(|want| want.will_be_met(&all));
            return Ok(comes || !self.notices.is_told);
        };
        let session = Session {
            why: Some(why),
            next_keeper: named,
            named_at,
            ..new_session(records, Role::Keeper, account, want)?
        };
        if self.start(records, session, None, now, mono)? {
            for live in self.live.values_mut() {
                live.silence_said |= live.silence(mono).is_some();
                if live.session.role == Role::Keeper {
                    live.who.clone_from(&who);
                }
            }
        } else {
            self.notices.lacks_keeper();
        }
        Ok(true)
    }

    /// One in each pass: a start takes seconds, and nobody is answered meanwhile.
    fn start_workers(
        &mut self,
        records: &mut Records,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        if self.is_finishing {
            return Ok(());
        }
        for task in tasks(records.ledger())? {
            if task.state != TaskState::Open {
                continue;
            }
            let want = task.model.as_deref().and_then(Want::read);
            let Some(account) = self.take_account(want.as_ref(), now)? else {
                continue;
            };
            let session = Session {
                task: Some(task.id.clone()),
                ..new_session(records, Role::Worker, account, want)?
            };
            if self.start(records, session, Some(task), now, mono)? {
                break;
            }
        }
        Ok(())
    }

    /// An account for the next session. `None`: it waits.
    fn take_account(&self, want: Option<&Want>, now: DateTime<Utc>) -> Result<Option<String>> {
        let all = self.config.tools.accounts()?;
        Ok(match pick(&all, &self.running(), want, now) {
            Pick::Use(id) => Some(id),
            _ => None,
        })
    }

    /// How many sessions of this goal use each account now.
    pub(crate) fn running(&self) -> BTreeMap<String, usize> {
        let mut running = BTreeMap::new();
        for live in self.live.values() {
            *running.entry(live.session.account.clone()).or_default() += 1;
        }
        running
    }

    /// Starts a session of the keeper, or of a worker for `task`. A start that fails is recorded as
    /// a session that failed. `true` when it runs.
    fn start(
        &mut self,
        records: &mut Records,
        mut session: Session,
        task: Option<Task>,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<bool> {
        let account = self.config.tools.change(&session.account, &mut |account| {
            account.limits.last_start = Some(now);
        })?;
        let launched = match self.launch(records, &mut session, task.as_ref(), &account, now) {
            Ok(Some(launched)) => launched,
            // Too little of the plan is left: the task has not failed, and the next pass takes another
            // account.
            Ok(None) => return Ok(false),
            Err(e) => {
                self.note_failed_start(records, session, &account, plain(e), now)?;
                if let Some(task) = task {
                    let id = task.id.clone();
                    if self.put_back(records, task)? {
                        self.clear(records, &id);
                    }
                }
                return Ok(false);
            }
        };
        record(records, "session.changed", &session)?;
        match task {
            Some(mut task) => {
                task.state = TaskState::Running;
                task.why = None;
                record(records, "task.changed", &task)?;
            }
            None => {
                self.told = last_of_owner(&messages(records.ledger())?);
                self.back_at = None;
            }
        }
        let (adapter, handle, folder) = launched;
        let live = Live {
            session,
            account,
            who: None,
            adapter,
            handle,
            folder,
            lines: Lines::default(),
            began_at: mono,
            spoke_at: mono,
            retry: None,
            retried: None,
            silence_said: false,
            shown: Vec::new(),
        };
        self.live.insert(live.session.id.clone(), live);
        Ok(true)
    }

    fn note_failed_start(
        &self,
        records: &mut Records,
        mut session: Session,
        account: &Account,
        words: String,
        now: DateTime<Utc>,
    ) -> Result<()> {
        session.state = SessionState::Ended;
        session.end = Some(SessionEnd::Failed);
        session.words = Some(words);
        self.config.tools.change_of(account, &mut |account| {
            let closes = what_it_closes(&session, SessionEnd::Failed);
            after(account, &closes, SessionEnd::Failed, None, &[], now);
        })?;
        record(records, "session.changed", &session)
    }

    /// `None` when the account could cost more than its plan, or was taken away.
    fn launch(
        &self,
        records: &Records,
        session: &mut Session,
        task: Option<&Task>,
        account: &Account,
        now: DateTime<Utc>,
    ) -> Result<Option<Launched>> {
        let tools = &self.config.tools;
        let dir = self.session_dir(records, &session.id);
        fresh_dir(&dir)?;
        let folder = self.config.work.join(task.map_or("keeper", |t| &t.id));
        fs::create_dir_all(&folder)?;

        let adapter = tools.adapter(account, session.effort.as_deref())?;
        let checked = adapter.preflight();
        session.tool_version = checked.tool_version.unwrap_or(session.tool_version.clone());
        if !checked.ok {
            let reason = checked.reason.map(|r| r.to_string());
            let words = checked.detail.or(reason).unwrap_or_default();
            return Err(refused(&words));
        }
        let mut read = account.clone();
        if account.is_unread(now) {
            let answer = adapter.probe_quota();
            read = tools.change_of(account, &mut |account| match &answer {
                Ok(answer) => note_limits(account, answer, now),
                Err(_) => note_no_answer(account, now),
            })?;
        }
        let model = session.model.as_deref().unwrap_or("");
        if read.beyond_plan(model, now).is_some() {
            return Ok(None);
        }

        // Only now: a copy of the project can take long.
        let (cwd, prompt) = match task {
            Some(task) => (
                folder.join("project"),
                self.worker_folder(records, &folder, task)?,
            ),
            None => {
                let prompt = self.keeper_folder(records, &folder, session, now)?;
                // Notes that cannot be copied hold up nobody: going back then leaves them.
                let kept = dir.join("notes");
                if self.keep_notes(&kept).is_err() {
                    remove(&kept)?;
                }
                (folder.clone(), prompt)
            }
        };
        ask::prepare(&folder, &self.config.ask_program)?;
        fs::write(dir.join("prompt.md"), prompt)?;
        // The owner may have taken it away meanwhile, and connected another one that has its number now:
        // nothing starts on it then.
        let is_it = |a: &Account| a.id == account.id && a.signed_in_at == account.signed_in_at;
        if !tools.accounts()?.iter().any(is_it) {
            return Ok(None);
        }
        let mut handle = adapter.start(&LegStartSpec {
            leg: session.id.clone(),
            model: session.model.clone().unwrap_or_default(),
            clone: cwd,
            brief: dir.join("prompt.md"),
            raw_dir: dir.join("raw"),
        })?;
        // From here on a crash must find the process.
        if let Err(e) = note_leader(&dir, handle.pgid) {
            let _ = adapter.stop(&mut handle);
            return Err(e);
        }
        Ok(Some((adapter, handle, folder)))
    }

    /// The folder of a worker, and its prompt. One that is there already goes on as it is: what git
    /// ignores would not be in a new copy.
    fn worker_folder(&self, records: &Records, folder: &Path, task: &Task) -> Result<String> {
        if fs::symlink_metadata(folder.join("project")).is_err() {
            self.versions.copy(&task.from, &folder.join("project"))?;
        }
        let ledger = records.ledger();
        let cut_off = versions(ledger)?.iter().any(|v| v.task == task.id);
        // All of them: the last one may have done nothing before its limit.
        let before = sessions(ledger)?.into_iter();
        let before = before.filter(|s| s.task.as_ref() == Some(&task.id));
        let before: Vec<_> = before
            .filter_map(|s| self.record_of(records, &s.id))
            .collect();
        let mut sets = instruments_in_use(ledger)?;
        sets.retain(|_| !task.no_instrument);
        let place = |set: Instrument| (instrument_dir(records, &set.id), set);
        let instruments: Vec<_> = sets.into_iter().map(place).collect();
        Ok(worker_prompt(&task.text, cut_off, &before, &instruments))
    }

    /// The folder of the keeper, with a new copy of the project, and its prompt.
    fn keeper_folder(
        &self,
        records: &Records,
        folder: &Path,
        session: &Session,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let ledger = records.ledger();
        let talk = talk(ledger)?;
        // A draft has no version before the first start: its keeper reads the project where it is.
        let course = Course::of(ledger)?;
        if !talk.is_draft || course.has_begun() {
            remove(&folder.join("project"))?;
            self.versions.copy(START, &folder.join("project"))?;
            fs::create_dir_all(folder.join("instruments"))?;
        }
        if fs::symlink_metadata(folder.join("notes.md")).is_err() {
            fs::write(folder.join("notes.md"), "")?;
        }
        let (mut said, whole) = talk_to_read(&talk);
        let by_owner = talk.messages.iter().filter(|m| m.who == Who::Owner);
        let before = talk.turns.iter().filter_map(|turn| match &turn.to {
            TurnTo::Talk { goal, .. } => Some(goal.as_str()),
            TurnTo::Work => None,
        });
        let by_owner = before
            .chain([talk.goal.as_str()])
            .chain(by_owner.map(|m| m.text.as_str()));
        let images = about_images(records.home_dir(), by_owner, talk.is_draft);
        if !images.is_empty() {
            said += &format!("{images}\n\n");
        }
        // Anew each time: what the owner took back is not in it any more.
        remove(&folder.join("talk.md"))?;
        if let Some(whole) = whole {
            fs::write(folder.join("talk.md"), whole)?;
        }
        // Later its own notes know of it, unless the owner went back: then they are older ones.
        let knows = match last_whole_wake(ledger)?.or(last_whole_work(ledger, &course)?) {
            Some(last) => went_back(ledger, last.started_at)?.is_none(),
            None => false,
        };
        // Of the work before a `/goal` they know when one that worked since has dealt with it.
        if let Some(at) = course.reopened_at() {
            let dealt = last_in_notes(ledger, &course)?.map(|s| s.started_at);
            if dealt < Some(at) {
                said += &self.about_stopped_work(ledger, &talk, dealt)?;
            }
        }
        let status = status(ledger)?.map(|s| (ago(s.at, now), s.text));
        let is_new = !knows || !has_text(&folder.join("notes.md"));
        let earlier = left_before(&self.config.work).filter(|_| is_new);
        let mut since = session.why.clone().unwrap_or_default();
        if self.is_finishing {
            since += ABOUT_FINISHING;
        }
        let since = since.as_str();
        if talk.is_draft {
            let project = &self.config.project;
            let is_again = course.has_begun();
            return Ok(draft_prompt(
                project,
                is_again,
                earlier.as_deref(),
                &said,
                since,
            ));
        }
        let accounts = self.how_they_stand(&self.config.tools.accounts()?, now);
        Ok(keeper_prompt(
            &talk.goal,
            &self.config.project,
            earlier.as_deref(),
            &said,
            status,
            since,
            &accounts,
        ))
    }

    /// What is told of the work before the owner opened the goal again, as far as no keeper has dealt
    /// with it: the last one that did began then.
    fn about_stopped_work(
        &self,
        l: &Ledger,
        talk: &Talk,
        dealt: Option<DateTime<Utc>>,
    ) -> Result<String> {
        let mut stopped = tasks(l)?;
        stopped.retain(|t| t.why.as_deref() == Some(FOR_THE_GOAL) && Some(t.at) >= dealt);
        let versions = versions(l)?;
        let line = |task: &Task| {
            let last = versions.iter().rfind(|v| v.task == task.id);
            let mut what = match last {
                Some(last) => format!("its work is {}", last.id),
                None => "nothing was kept".to_string(),
            };
            let folder = self.config.work.join(&task.id).join("project");
            if self.has_more.contains(&task.id) && folder.is_dir() {
                what += &format!("; what git ignores is still in `{}`", folder.display());
            }
            format!("{} ({what})", task.id)
        };
        let stopped: Vec<_> = stopped.iter().map(line).collect();
        // The owner may have opened it more than once since, and gone back to the goal of now.
        let turns = talk.turns.iter().filter(|turn| Some(turn.at) >= dealt);
        let (mut is_same, mut measured) = (true, Vec::new());
        for turn in turns {
            let TurnTo::Talk {
                goal,
                first_call,
                last_call,
            } = &turn.to
            else {
                continue;
            };
            if talk.is_draft || goal.trim() != talk.goal.trim() {
                is_same = false;
                let last = last_call.as_ref();
                measured.extend(last.map(|last| of_calls(first_call.as_deref(), last)));
            }
        }
        let measured = measured.join(" and ");
        Ok(about_reopened(talk.is_draft, is_same, &stopped, &measured))
    }

    /// Ends every call and every session, with what the sessions left running, and puts the tasks
    /// back. `true` when nothing of them runs any more.
    fn stop_all(&mut self, records: &mut Records, why: &str, now: DateTime<Utc>) -> bool {
        let mut gone = self.cut_off_calls(records, why, now).unwrap_or(false);
        for id in self.live.keys().cloned().collect::<Vec<_>>() {
            let ended = self.end_session(records, &id, Over::Hx(SessionEnd::Stopped), now);
            gone &= ended.unwrap_or(false);
        }
        self.end_rest(&self.config.work);
        self.show_turn(records);
        self.awake.let_go();
        self.notices = Notices::default();
        gone
    }

    /// Ends what the sessions of `folder` have left running. What an instrument has started is not
    /// theirs: a call can work in the folder of a worker. Whatever works in the data of an instrument
    /// may belong to its service, and stays until the last service has ended.
    pub(crate) fn end_rest(&self, folder: &Path) {
        let mut groups: Vec<u32> = self.calls.iter().map(Running::group).collect();
        groups.extend(self.services.values().flat_map(Service::groups));
        let own = self.keeper_dir().join("instruments");
        let own = fs::canonicalize(&own).unwrap_or(own);
        // `NAME/data/...`
        let is_data = |place: &Path| {
            let below = place.strip_prefix(&own).ok();
            let below = below.filter(|_| !self.services.is_empty());
            below.and_then(|p| p.iter().nth(1)) == Some("data".as_ref())
        };
        end_leftovers(folder, |group, place| {
            groups.contains(&group) || is_data(place)
        });
    }

    fn session_dir(&self, records: &Records, id: &str) -> PathBuf {
        records.home_dir().join("sessions").join(id)
    }

    /// What the tool of a session has printed, if it was started.
    pub(crate) fn record_of(&self, records: &Records, id: &str) -> Option<PathBuf> {
        let record = self.session_dir(records, id).join("raw/stdout.jsonl");
        record.is_file().then_some(record)
    }

    pub(crate) fn keeper_dir(&self) -> PathBuf {
        self.config.work.join("keeper")
    }
}

/// The folder of the keeper of an earlier goal of the same project: `work/<project>/<n>/keeper`. The
/// newest one in which a keeper left something; what cannot be read is passed over.
fn left_before(work: &Path) -> Option<PathBuf> {
    let number = |goal: &Path| goal.file_name()?.to_str()?.parse::<u64>().ok();
    let own = number(work)?;
    let goals = entries(work.parent()?).into_iter();
    let mut earlier: Vec<_> = goals
        .filter_map(|goal| Some((number(&goal).filter(|n| *n < own)?, goal.join("keeper"))))
        .collect();
    earlier.retain(|(_, keeper)| {
        has_text(&keeper.join("notes.md")) || !entries(&keeper.join("instruments")).is_empty()
    });
    earlier.into_iter().max().map(|(_, keeper)| keeper)
}

fn has_text(file: &Path) -> bool {
    fs::metadata(file).is_ok_and(|found| found.len() > 0)
}

/// A session that runs, and its work folder.
type Launched = (Box<dyn Adapter>, SessionHandle, PathBuf);

impl Live {
    /// The session, with the model that has answered in it up to now.
    pub(crate) fn as_it_is(&self) -> Session {
        let mut session = self.session.clone();
        let parsed = self.adapter.events(&self.handle).unwrap_or_default();
        note_who_answered(&mut session, &parsed.models);
        session
    }

    fn is_silent(&self, mono: StdDuration, how_long: StdDuration) -> bool {
        mono.saturating_sub(self.spoke_at) >= how_long
    }

    /// What the keeper hears of a worker from which nothing comes. One that tried again and then says
    /// nothing may have got through, and think: it has to go on trying for that long.
    fn silence(&self, mono: StdDuration) -> Option<&'static str> {
        let retries = |(since, last): (StdDuration, StdDuration)| last - since >= RETRYING;
        if self.retried.is_some_and(retries) {
            Some("has only been retrying for a long time: its tool gets no answer")
        } else {
            self.is_silent(mono, SILENT)
                .then_some("has said nothing for a long time")
        }
    }
}

fn new_session(
    records: &Records,
    role: Role,
    account: String,
    want: Option<Want>,
) -> Result<Session> {
    let named = want.as_ref().and_then(|w| w.effort.clone());
    let usual = place(&account).and_then(|(vendor, _)| usual_effort(VENDORS[vendor]));
    Ok(Session {
        id: next_id(records.ledger(), "w")?,
        role,
        task: None,
        account,
        model: want.and_then(|w| w.model),
        is_usual_effort: named.is_none() && usual.is_some(),
        effort: named.or(usual.map(str::to_string)),
        answered: None,
        in_place_of: None,
        tool_version: "unknown".to_string(),
        why: None,
        state: SessionState::Started,
        end: None,
        words: None,
        wake_at: None,
        next_keeper: None,
        named_at: None,
        seen: Vec::new(),
        started_at: DateTime::UNIX_EPOCH,
        ended_at: None,
    })
}

/// Puts on record which model answered, and whether it was another one than it should have been.
pub fn note_who_answered(session: &mut Session, models: &Models) {
    let Some(first) = &models.first else { return };
    let last = models.other.as_ref().unwrap_or(first);
    let asked = session.model.as_ref().filter(|m| !is_same_model(m, last));
    let is_other = models.other.is_some() || asked.is_some();
    // The name of a family says less than the model that began.
    let named = asked.filter(|m| !is_same_model(m, first)).or(Some(first));
    session.in_place_of = named.filter(|_| is_other).cloned();
    session.answered = Some(last.clone());
}

/// Why the keeper has to be woken, in one line: what has happened since the start of its last
/// session that ended by itself. `all` are the accounts, and `silent` the sentences on workers from
/// which nothing has come for a long time.
pub fn wake_reason(
    l: &Ledger,
    all: &[Account],
    silent: &[String],
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let last = last_keeper(l)?;
    if is_held(l, last.as_ref())? {
        return Ok(None);
    }
    let why = what_happened(l, all, silent, now)?;
    // The one that talked before the start did none of the work, and one that worked none of the talk.
    let since = Course::of(l)?.since();
    let last = last.filter(|s| !s.is_whole() && s.started_at >= since);
    let (Some(why), Some(last)) = (&why, last) else {
        return Ok(why);
    };
    // Its notes do not say what that one has done already.
    match last.end {
        Some(SessionEnd::Failed) => {}
        Some(SessionEnd::Interrupted) => {
            return Ok(Some(format!("{why}; the owner stopped your last session")))
        }
        _ => return Ok(Some(format!("{why}; your last session was cut off"))),
    }
    let effort = last.asked_effort().map(|e| format!("@{e}"));
    let effort = effort.unwrap_or_default();
    let model = last.model.map(|m| format!("/{m}")).unwrap_or_default();
    let who = format!("{}{model}{effort}", last.account);
    let words = last.words.unwrap_or_default().replace('\n', " ");
    Ok(Some(format!(
        "{why}; your last session, as {who}, failed: {words}"
    )))
}

/// The owner stopped the last keeper, and has not written since: nothing starts another one.
fn is_held(l: &Ledger, last: Option<&Session>) -> Result<bool> {
    let interrupted = last.filter(|s| s.end == Some(SessionEnd::Interrupted));
    let Some(at) = interrupted.and_then(|s| s.ended_at) else {
        return Ok(false);
    };
    if Course::of(l)?.since() >= at {
        return Ok(false);
    }
    let is_new = |m: &Message| m.who == Who::Owner && m.at >= at;
    Ok(!messages(l)?.iter().any(is_new) && went_back(l, at)?.is_none())
}

/// Whom the next keeper is asked to be: what a keeper named, or what the owner chose in the window,
/// whichever was said later.
pub fn who_is_next(last: Option<&Session>, choice: Option<&KeeperChoice>) -> Option<String> {
    let named = last.and_then(|s| Some((s.named_at, s.next_keeper.clone()?)));
    match (named, choice) {
        (Some((at, _)), Some(choice)) if at.is_none_or(|at| at <= choice.at) => choice.who.clone(),
        (Some((_, who)), _) => Some(who),
        (None, choice) => choice?.who.clone(),
    }
}

fn vendor_of(session: &Session) -> Option<ProviderKind> {
    place(&session.account).map(|(vendor, _)| VENDORS[vendor])
}

/// What a session closes on its account when it ends like this.
fn what_it_closes(session: &Session, end: SessionEnd) -> String {
    let model = session.model.as_deref().unwrap_or_default();
    match session.asked_effort() {
        Some(effort) if end == SessionEnd::Failed => format!("{model}@{effort}"),
        _ => model.to_string(),
    }
}

fn last_keeper(l: &Ledger) -> Result<Option<Session>> {
    let mut all = sessions(l)?.into_iter();
    Ok(all.rfind(|s| s.role == Role::Keeper))
}

fn what_happened(
    l: &Ledger,
    all: &[Account],
    silent: &[String],
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let last = last_whole_wake(l)?;
    let (talk, course) = (talk(l)?, Course::of(l)?);
    // After a talk the work goes on from what the last keeper that worked has dealt with: what ended
    // since, also during the talk, is told now.
    let before = match (&last, talk.is_draft) {
        (None, false) => last_in_notes(l, &course)?,
        _ => last.clone(),
    };
    let first = match talk.is_draft {
        true => talk.since,
        false => course.first_start(),
    };
    let since = before.as_ref().map_or(first, |s| s.started_at);
    // In a talk only the owner starts a keeper.
    let is_told = |at: DateTime<Utc>| !talk.is_draft && at >= since;
    let mut why = Vec::new();
    // A draft begins with a message of the owner, and that is the reason.
    if last.is_none() && !talk.is_draft {
        let how = match talk.started_at {
            Some(_) if course.reopened_at().is_some() => "the owner has started the goal again",
            Some(_) => "the owner has started the goal",
            None => "the owner has just given you this goal",
        };
        why.push(how.to_string());
    }
    let mut said = talk.messages;
    let heard = since.max(talk.since);
    said.retain(|m| m.at >= heard);
    // What the last one has read is no news, unless its notes are gone.
    let mut seen = before.map(|s| s.seen).unwrap_or_default();
    let is_new = |m: &Message| m.who == Who::Owner && !seen.contains(&m.id);
    if said.iter().any(is_new) {
        why.push(WROTE.to_string());
    }
    if went_back(l, heard)?.is_some() {
        why.push(WENT_BACK.to_string());
    }
    if went_back(l, since)?.is_some_and(|to| talk.is_draft || course.is_work(to.at)) {
        seen.clear();
    }
    let mut has_read = false;
    let mut is_unread = |id: &String| {
        has_read |= seen.contains(id);
        !seen.contains(id)
    };
    let tasks = tasks(l)?;
    let is_over = |t: &&Task| t.state == TaskState::Ended && is_told(t.at) && is_unread(&t.id);
    let over = tasks.iter().filter(is_over);
    why.extend(over.map(|t| format!("{} ended", t.id)));
    let mut spoke = wakes(l)?;
    spoke.retain(|k| is_told(k.at) && is_unread(&k.id));
    why.extend(last_of(what_they_said(&spoke), "wakes"));
    // A worker that is at work reads how its own calls ended.
    let find = |id: &Option<String>| tasks.iter().find(|t| Some(&t.id) == id.as_ref());
    let is_heard = |id: &Option<String>| find(id).is_some_and(|t| t.state == TaskState::Running);
    // Who stopped a call knows of it, but the one of the talk did none of the work.
    let is_news = |c: &Call| c.is_news() || c.ended_at.is_some_and(|at| !course.is_work(at));
    let mut is_new = |c: &Call| is_news(c) && c.ended_at.is_some_and(is_told) && is_unread(&c.id);
    let ended = calls(l)?
        .into_iter()
        .filter(|c| is_new(c) && !is_heard(&c.task));
    let mut ended = by_end(ended.collect());
    // Those that ended while their worker was at work come first: they are the ones to leave out.
    ended.sort_by_key(|c| find(&c.task).is_none_or(|t| c.ended_at > Some(t.at)));
    why.extend(last_of(
        ended.iter().map(how_a_call_ended).collect(),
        "calls",
    ));
    why.extend_from_slice(silent);
    let wake_at = last.as_ref().and_then(|s| s.wake_at);
    if wake_at.is_some_and(|at| at <= now) {
        why.push("the time you asked for has come".to_string());
    }
    // No reason by itself: a worker that builds one puts it in use many times. A look at its task
    // shows it too.
    let mut sets = instruments(l)?;
    sets.retain(|o| is_told(o.at));
    let by_worker = |o: &Instrument| {
        let task = o.task.as_ref()?;
        Some(format!("{task} put {} in use as {}", o.name, o.id))
    };
    let sets = last_of(sets.iter().filter_map(by_worker).collect(), "sets");
    let Some(last) = last.filter(|_| why.is_empty() && !talk.is_draft) else {
        why.extend(sets);
        return Ok((!why.is_empty()).then(|| why.join("; ")));
    };

    let something_comes = wake_at.is_some() || is_work_open(l, all)?;
    // One that has read a new end has done something: the goal must not stand still after it.
    let said_so = !has_read && last.why.is_some_and(|why| why.starts_with(NOTHING_PLANNED));
    let gave = said.iter().any(|m| m.result.is_some());
    let why = [vec![NOTHING_PLANNED.to_string()], sets]
        .concat()
        .join("; ");
    Ok((!something_comes && !said_so && !gave).then_some(why))
}

/// `c7 (records, t3.2) ended: LINE`
fn how_a_call_ended(call: &Call) -> String {
    let version = call.version.iter().map(|v| format!(", {v}"));
    let what = format!("{}{}", call.instrument, version.collect::<String>());
    let verb = match call.end.as_deref() {
        Some(ENDED) => "ended: ",
        Some(end) if end.starts_with(CUT_OFF) => "was ",
        _ => "",
    };
    format!("{} ({what}) {verb}{}", call.id, call.result())
}

/// One line for each call or service that spoke: `queue says: TEXT (and 12 before)`.
pub(crate) fn what_they_said(wakes: &[Wake]) -> Vec<String> {
    let mut last: Vec<(&Wake, usize)> = Vec::new();
    for wake in wakes.iter().rev() {
        let source = (&wake.instrument, &wake.call);
        let known = last
            .iter_mut()
            .find(|(k, _)| (&k.instrument, &k.call) == source);
        match known {
            Some((_, before)) => *before += 1,
            None => last.push((wake, 0)),
        }
    }
    let line = |(wake, before): (&Wake, usize)| {
        let who = match &wake.call {
            Some(call) => format!("{call} ({})", wake.instrument),
            None => wake.instrument.clone(),
        };
        let before = match before {
            0 => String::new(),
            n => format!(" (and {n} before)"),
        };
        format!("{who} says: {}{before}", wake.text)
    };
    last.into_iter().rev().map(line).collect()
}

/// The last ones, and how many more there are.
fn last_of(mut lines: Vec<String>, what: &str) -> Vec<String> {
    let more = lines.len().saturating_sub(NAMED);
    lines.drain(..more);
    if more > 0 {
        lines.push(format!("and {more} more {what}"));
    }
    lines
}

/// Whether a task or a call goes on or comes. A task that names an account which only the owner
/// can make usable again, or whose tool does not say how much of a plan with paid usage is left, does
/// not come: the keeper has to hear of it.
fn is_work_open(l: &Ledger, all: &[Account]) -> Result<bool> {
    let want = |t: &Task| t.model.as_deref().and_then(Want::read);
    let is_open = |t: &Task| match t.state {
        TaskState::Running => true,
        TaskState::Open => want(t).is_none_or(|want| want.will_be_met(all)),
        TaskState::Ended | TaskState::Stopped => false,
    };
    Ok(tasks(l)?.iter().any(is_open) || calls(l)?.iter().any(|c| c.end.is_none()))
}

/// Appends a record as the runner. The structs of [`hx_core::keeper`] leave the times out.
pub(crate) fn record(records: &mut Records, event: &str, data: &impl Serialize) -> Result<()> {
    let data: Value = serde_json::to_value(data)?;
    records.ledger_mut().append(event, "runner", data)?;
    Ok(())
}

pub(crate) fn find_task(l: &Ledger, id: &str) -> Result<Task> {
    let found = tasks(l)?.into_iter().find(|t| t.id == id);
    found.ok_or_else(|| refused(&format!("there is no task {id}")))
}

pub(crate) fn find_version(l: &Ledger, id: &str) -> Result<Version> {
    let found = versions(l)?.into_iter().find(|v| v.id == id);
    found.ok_or_else(|| refused(&format!("there is no version {id}")))
}

/// The last session of the keeper that is whole: what came before it is dealt with. While the goal is
/// worked on none that only talked about it counts, and in a talk none that worked.
fn last_whole_wake(l: &Ledger) -> Result<Option<Session>> {
    let since = Course::of(l)?.since();
    let whole = |s: &Session| s.role == Role::Keeper && s.is_whole() && s.started_at >= since;
    Ok(sessions(l)?.into_iter().rev().find(whole))
}

/// The last one that worked, also when the owner has opened the goal again since.
fn last_whole_work(l: &Ledger, course: &Course) -> Result<Option<Session>> {
    let mut all = sessions(l)?.into_iter().rev();
    Ok(all.find(|s| is_whole_work(s, course)))
}

/// The last one that worked and whose notes are still there: the owner has not gone back to before it.
fn last_in_notes(l: &Ledger, course: &Course) -> Result<Option<Session>> {
    let all = sessions(l)?.into_iter().rev();
    for session in all.filter(|s| is_whole_work(s, course)) {
        let to = went_back(l, session.started_at)?;
        if !to.is_some_and(|back| has_heard(&session, &back)) {
            return Ok(Some(session));
        }
    }
    Ok(None)
}

/// Whether a keeper was there for the words that the owner went back to.
fn has_heard(s: &Session, back: &WentBack) -> bool {
    let was_there = !back.is_reworded && s.ended_at.is_none_or(|end| end >= back.at);
    was_there || s.started_at >= back.at
}

fn is_whole_work(s: &Session, course: &Course) -> bool {
    s.role == Role::Keeper && s.is_whole() && course.is_work(s.started_at)
}

fn of_owner(messages: &[Message]) -> Vec<String> {
    let said = messages.iter().filter(|m| m.who == Who::Owner);
    said.map(|m| m.id.clone()).collect()
}

pub(crate) fn last_of_owner(messages: &[Message]) -> Option<String> {
    let mut said = messages.iter().rev();
    said.find(|m| m.who == Who::Owner).map(|m| m.id.clone())
}

fn last_words(parsed: &ParsedStream) -> Option<String> {
    let mut events = parsed.events.iter().rev();
    events.find_map(|e| match &e.kind {
        NormalEventKind::Text { text, .. } if !text.trim().is_empty() => Some(as_kept(text.trim())),
        _ => None,
    })
}

/// What a record holds of the last words of a session. Some are longer, and then it says so.
fn as_kept(said: &str) -> String {
    if said.len() <= SAID_MAX_BYTES {
        return said.to_string();
    }
    let room = SAID_MAX_BYTES - WAS_CUT.len();
    format!("{}{WAS_CUT}", truncate_str_chars(said, room))
}

const WAS_CUT: &str = "\n[cut here by hx: all of it is in the record of the session]";

fn not_kept(e: &BenchError) -> String {
    format!("its work could not be kept: {e}")
}

/// A refusal: an answer for the one who asked, and no fault.
pub(crate) fn refused(words: &str) -> BenchError {
    BenchError::Refused(words.to_string())
}

/// Removes what is at `path`. A link is removed and never followed: an agent may have made it.
pub(crate) fn remove(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => Ok(remove_tree_force(path)?),
        Ok(_) => Ok(fs::remove_file(path)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Removes the folder of a task. It is moved aside first: after a crash in between, what is left of it
/// would be taken for the work.
fn remove_whole(folder: &Path) -> Result<()> {
    let gone = folder.with_extension(GONE);
    remove(&gone)?;
    match fs::rename(folder, &gone) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => remove(&gone),
    }
}

pub(crate) fn entries(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|e| e.path()).collect()
}

pub(crate) fn fresh_dir(path: &Path) -> Result<()> {
    remove(path)?;
    Ok(fs::create_dir_all(path)?)
}

/// Writes a program that agents start. By name and rename, so a link in its place is replaced.
pub(crate) fn write_program(path: &Path, text: &str) -> Result<()> {
    atomic_write_bytes(path, text.as_bytes())?;
    Ok(fs::set_permissions(
        path,
        fs::Permissions::from_mode(0o755),
    )?)
}

pub(crate) fn note_leader(dir: &Path, group: u32) -> Result<()> {
    let started = started_at(group);
    atomic_write_json(&dir.join("pid.json"), &Leader { group, started })
}

/// Ends the process group named in `dir`, if it still is the one that was started for it.
pub(crate) fn end_leftover(dir: &Path) {
    let raw = fs::read(dir.join("pid.json")).unwrap_or_default();
    let Ok(leader) = serde_json::from_slice::<Leader>(&raw) else {
        return;
    };
    // While a group lives its number is given to nobody else, so a group whose leader has gone is
    // still ours. A leader that started at another time is not.
    let now = started_at(leader.group);
    if is_process_group_alive(leader.group) && (now.is_none() || now == leader.started) {
        stop_process_group(leader.group, STOP_GRACE);
    }
    let _ = forget_leader(dir);
}

pub(crate) fn forget_leader(dir: &Path) -> std::io::Result<()> {
    fs::remove_file(dir.join("pid.json"))
}

/// When a process started, as `ps` says it.
#[cfg(not(target_os = "linux"))]
fn started_at(pid: u32) -> Option<String> {
    let mut ps = std::process::Command::new("/bin/ps");
    ps.env("LC_ALL", "C")
        .args(["-o", "lstart=", "-p", &pid.to_string()]);
    let said = String::from_utf8(ps.output().ok()?.stdout).ok()?;
    Some(said.trim().to_string()).filter(|s| !s.is_empty())
}
