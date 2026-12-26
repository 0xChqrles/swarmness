//! What the supervisor does for a goal with a keeper and workers, in place of its scheduler
//! (`docs/spec/12-strategist-and-owner-loop.md` §15, `docs/spec/07-quota.md` §13).
//!
//! The ledger holds everything that has to outlive this process. What is only in memory (the live
//! sessions, their clocks, the call of the instrument) is made again by
//! [`Supervisor::with_keeper`].

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{after, how_it_ended, note_limits, pick, Account, Pick, Tools, Want};
use hx_adapters::types::{
    LegCeilings, LegStartSpec, NormalEventKind, ParsedStream, SessionHandle, StopReason,
};
use hx_adapters::wall::{check_wall, Wall};
use hx_adapters::{is_process_group_alive, stop_process_group, Adapter};
use hx_core::keeper::{
    instrument_in_use, messages, next_id, page_online, sessions, tasks, versions, Message, Role,
    Session, SessionEnd, SessionState, Task, TaskState, Version, Who, GOAL, SAID_MAX_BYTES, START,
};
use hx_core::{load_charter, Ledger};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::alerts::AlertSink;
use crate::ask;
use crate::bench::BenchService;
use crate::common::{
    atomic_write_bytes, atomic_write_json, plain, remove_tree_force, truncate_str_chars,
    BenchError, Result,
};
use crate::instrument::{instrument_dir, Call};
use crate::keeper_prompt::{keeper_prompt, worker_prompt};
use crate::leftovers::end_leftovers;
use crate::page::PageRun;
use crate::supervisor::{run_until, Supervisor};
use crate::versions::Versions;

/// Without new output for this long, a worker is a reason to wake the keeper, and so is a call of
/// the instrument that takes this long. PROPOSED.
pub(crate) const SILENT: StdDuration = StdDuration::from_secs(45 * 60);
/// How long a keeper may be silent. PROPOSED.
const TOO_LONG: StdDuration = StdDuration::from_secs(2 * 3600);
/// A longer time between two passes means that the Mac slept: nobody was silent then.
const SLEPT: StdDuration = StdDuration::from_secs(120);
/// Below this many free bytes nothing starts. PROPOSED.
pub const DISK_LEFT: u64 = 1_000_000_000;
pub(crate) const STOP_GRACE: StdDuration = StdDuration::from_secs(1);
/// The reason of the one wake that nothing asked for.
const NOTHING_PLANNED: &str = "nothing is running and nothing is planned";

pub struct KeeperConfig {
    pub root: PathBuf,
    pub work: PathBuf,
    pub project: PathBuf,
    pub tools: Arc<dyn Tools>,
    /// `hx-ask-goal`.
    pub ask_program: PathBuf,
}

pub(crate) struct KeeperLoop {
    pub(crate) config: KeeperConfig,
    pub(crate) versions: Versions,
    pub(crate) live: BTreeMap<String, Live>,
    pub(crate) call: Option<Call>,
    /// By version: when its measure is asked for, or asked for again. One that is not in here is
    /// asked for now.
    pub(crate) due: BTreeMap<String, StdDuration>,
    pub(crate) page: PageRun,
    /// The last message of the owner that the running keeper was given: an answer to it brings only
    /// newer ones.
    pub(crate) told: Option<String>,
    /// While it runs, the Mac does not go to sleep by itself.
    awake: Option<Child>,
    last_pass: Option<StdDuration>,
}

pub(crate) struct Live {
    pub(crate) session: Session,
    adapter: Box<dyn Adapter>,
    handle: SessionHandle,
    /// Its own work folder, which holds `ask`, `outbox/` and `inbox/`.
    folder: PathBuf,
    /// How much it had written at the last look, and when that grew.
    written: u64,
    grew_at: StdDuration,
    silence_said: bool,
}

/// What ended a session.
pub(crate) enum Over {
    Itself,
    Hx(SessionEnd),
    /// The keeper, and its reason: only then the task does not go on.
    Keeper(String),
}

/// `pid.json` beside what was started: what a later supervisor may stop.
#[derive(Serialize, Deserialize)]
struct Leader {
    group: u32,
    /// When it started, as `ps` says it: a number alone may belong to somebody else by then.
    started: Option<String>,
}

impl<S: AlertSink> Supervisor<S> {
    /// Takes up a goal, after a crash too: no session is taken over, and no work is lost.
    pub fn with_keeper(mut self, config: KeeperConfig) -> Result<Self> {
        let root = config.root.clone();
        let mut keeper = KeeperLoop {
            versions: Versions::open(self.bench.home_dir()),
            config,
            live: BTreeMap::new(),
            call: None,
            due: BTreeMap::new(),
            page: PageRun::default(),
            told: None,
            awake: None,
            last_pass: None,
        };
        keeper.recover(&mut self.bench)?;
        self.keeper = Some(keeper);
        // A goal that is stopped or closed ends well without the wall, and is not tried again.
        if !self.nothing_left_to_do() {
            check_wall(&root)?;
        }
        Ok(self)
    }

    pub(crate) fn tick_keeper(&mut self, now: DateTime<Utc>, now_mono: StdDuration) -> Result<()> {
        let may_start = !self.disk_above_watermark && !self.host_faults.leases_suspended();
        let Some(keeper) = self.keeper.as_mut() else {
            return Ok(());
        };
        if !is_open(self.bench.ledger())? {
            keeper.stop_page();
            keeper.stop_all(&mut self.bench, now);
            return keeper.clear_all(&mut self.bench);
        }
        keeper.answer_requests(&mut self.bench, now)?;
        keeper.collect_ended(&mut self.bench, now)?;
        keeper.watch_silence(&mut self.bench, now, now_mono)?;
        keeper.see_to_measures(&mut self.bench, now_mono, may_start)?;
        let mut is_wanted = false;
        if may_start {
            is_wanted = keeper.start_keeper(&mut self.bench, now, now_mono)?;
            keeper.start_workers(&mut self.bench, now, now_mono)?;
        }
        let is_needed = is_wanted || keeper.has_work(self.bench.ledger())?;
        keeper.keep_awake(is_needed);
        Ok(())
    }

    /// Runs in every pass, also in one of a goal that is stopped: the page stays up then.
    pub(crate) fn tick_page(&mut self, now: DateTime<Utc>, now_mono: StdDuration) -> Result<()> {
        match self.keeper.as_mut() {
            Some(keeper) => keeper.see_to_page(&mut self.bench, now, now_mono),
            None => Ok(()),
        }
    }

    /// Ends every session and the call of the instrument.
    pub(crate) fn stop_sessions(&mut self) -> bool {
        let now = self.clock.now();
        match self.keeper.as_mut() {
            Some(keeper) => keeper.stop_all(&mut self.bench, now),
            None => true,
        }
    }

    /// Whether the goal is stopped or closed, no session lives and no page is online.
    pub fn nothing_left_to_do(&self) -> bool {
        let Some(keeper) = &self.keeper else {
            return true;
        };
        let l = self.bench.ledger();
        let is_open = is_open(l).unwrap_or(false);
        let is_online = is_open && page_online(l).is_ok_and(|p| p.is_some());
        keeper.live.is_empty() && !is_online && !keeper.page.runs() && (self.stopped || !is_open)
    }
}

/// Runs until nothing is left to do. Whatever ends it, no agent and no page goes on without it.
pub fn run_goal<S: AlertSink>(sup: &mut Supervisor<S>, stop: &AtomicBool) -> Result<()> {
    let done = run_until(sup, stop, Supervisor::nothing_left_to_do);
    if let Some(keeper) = &mut sup.keeper {
        keeper.stop_page();
    }
    sup.stop_sessions();
    done
}

impl KeeperLoop {
    /// Ends what an earlier supervisor left behind.
    fn recover(&mut self, bench: &mut BenchService) -> Result<()> {
        // A session that was started just before a crash is not in the ledger yet.
        end_leftover(&self.session_dir(bench, &next_id(bench.ledger(), "w")?));
        let all = sessions(bench.ledger())?;
        for mut session in all.into_iter().filter(|s| s.state == SessionState::Started) {
            end_leftover(&self.session_dir(bench, &session.id));
            session.state = SessionState::Ended;
            session.end = Some(SessionEnd::Lost);
            if let Some(task) = &session.task {
                end_leftovers(&self.config.work.join(task), None);
                session.words = self.keep(bench, task, None).err().map(|e| not_kept(&e));
            }
            record(bench, "session.changed", &session)?;
        }
        for task in tasks(bench.ledger())? {
            if task.state == TaskState::Running {
                self.put_back(bench, task)?;
            }
        }
        self.recover_measures(bench)?;
        self.recover_page(bench);
        Ok(())
    }

    fn answer_requests(&mut self, bench: &mut BenchService, now: DateTime<Utc>) -> Result<()> {
        for session in self.live.keys().cloned().collect::<Vec<_>>() {
            // An answer to another session may have ended this one.
            let Some(live) = self.live.get(&session) else {
                continue;
            };
            let folder = live.folder.clone();
            for request in ask::take_requests(&folder) {
                let reply = self.answer(bench, &session, request, now)?;
                // A session that broke its own inbox does not hear the answer.
                let _ = ask::send_reply(&folder, &reply);
            }
        }
        Ok(())
    }

    fn collect_ended(&mut self, bench: &mut BenchService, now: DateTime<Utc>) -> Result<()> {
        let mut ended = Vec::new();
        for (id, live) in &mut self.live {
            if live.adapter.try_wait(&mut live.handle).unwrap_or(true) {
                ended.push(id.clone());
            }
        }
        for id in ended {
            self.end_session(bench, &id, Over::Itself, now)?;
        }
        Ok(())
    }

    /// Ends one session: its processes, its work, its account and its records, in this order. `true`
    /// when nothing of it runs any more.
    pub(crate) fn end_session(
        &mut self,
        bench: &mut BenchService,
        id: &str,
        over: Over,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let Some(mut live) = self.live.remove(id) else {
            return Ok(true);
        };
        if !matches!(over, Over::Itself) {
            let _ = live.adapter.stop(&mut live.handle, StopReason::OwnerStop);
        }
        // What the session started goes with it: it could still write in the folder that is kept.
        let gone = stop_process_group(live.handle.pgid, STOP_GRACE);
        if live.session.task.is_some() {
            end_leftovers(&live.folder, None);
        }
        let parsed = live.adapter.events(&live.handle).unwrap_or_default();

        let mut session = live.session;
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
            Over::Keeper(_) => SessionEnd::Stopped,
        };
        let mut seen = parsed.quota_samples.clone();
        seen.extend(answer.clone().unwrap_or_default());
        let started = live.handle.started_at;
        let noted = self.config.tools.change(&session.account, &mut |account| {
            if let Some(answer) = &answer {
                note_limits(account, answer, now);
            }
            let model = session.model.as_deref().unwrap_or_default();
            after(account, model, started, end, resets_at, &seen, now);
        });
        if let Err(e) = noted {
            words.push(format!("the limits of its account could not be saved: {e}"));
        }
        let said = last_words(&parsed);
        let mut is_kept = true;
        if let Some(task) = &session.task {
            let failed = self.keep(bench, task, said.as_deref()).err();
            is_kept = failed.is_none();
            words.extend(failed.map(|e| not_kept(&e)));
        }

        session.state = SessionState::Ended;
        session.end = Some(end);
        session.words = (!words.is_empty()).then(|| words.join("; "));
        forget_who_failed(&mut session);
        record(bench, "session.changed", &session)?;
        match &session.task {
            Some(id) => {
                let mut task = find_task(bench.ledger(), id)?;
                task.said = said.or(task.said);
                let is_over = if let Over::Keeper(why) = over {
                    task.state = TaskState::Stopped;
                    task.why = Some(why);
                    record(bench, "task.changed", &task)?;
                    true
                } else {
                    self.put_back(bench, task)?
                };
                if is_over && is_kept {
                    let _ = remove(&live.folder);
                }
            }
            // What this keeper was told and did not finish with, the next one is told again.
            None if end != SessionEnd::Ended => {
                self.live.values_mut().for_each(|l| l.silence_said = false);
                if let Some(call) = &mut self.call {
                    call.length_said = false;
                }
            }
            None => {}
        }
        Ok(gone)
    }

    /// Writes what becomes of a task whose session has ended. It is over when the worker ended by
    /// itself, or when two sessions in a row failed: a third would fail too. `true` when it is over.
    fn put_back(&self, bench: &mut BenchService, mut task: Task) -> Result<bool> {
        let mut last = sessions(bench.ledger())?;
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
        record(bench, "task.changed", &task)?;
        Ok(is_over)
    }

    /// Keeps the present state of a worker's folder as the next version of its task, or finds that
    /// the last one is the same. `said` are the last words of the worker.
    pub(crate) fn keep(
        &self,
        bench: &mut BenchService,
        task: &str,
        said: Option<&str>,
    ) -> Result<Version> {
        let folder = self.config.work.join(task).join("project");
        let task = find_task(bench.ledger(), task)?;
        let mut mine = versions(bench.ledger())?;
        mine.retain(|v| v.task == task.id);
        let id = format!("{}.{}", task.id, mine.len() + 1);
        let last = mine.pop();
        let words = said.or(task.said.as_deref()).unwrap_or(&task.text);
        let before = last.as_ref().map(|v| v.id.as_str());
        let kept = self
            .versions
            .keep(&folder, &task.from, before, &id, words)?;
        if let Some(last) = last.filter(|v| v.commit == kept.commit) {
            return Ok(last);
        }
        let version = Version {
            id,
            task: task.id,
            from: Some(task.from),
            commit: kept.commit,
            left_out: kept.left_out,
            measures: Vec::new(),
            at: DateTime::UNIX_EPOCH,
        };
        record(bench, "version.kept", &version)?;
        Ok(version)
    }

    /// Removes the folder of a task that does not go on, unless keeping it failed.
    pub(crate) fn clear(&self, bench: &mut BenchService, task: &str) {
        let folder = self.config.work.join(task);
        let is_empty = fs::symlink_metadata(folder.join("project")).is_err();
        if is_empty || self.keep(bench, task, None).is_ok() {
            let _ = remove(&folder);
        }
    }

    /// The same for the whole goal, when it is closed. The keeper's notes and instrument stay.
    fn clear_all(&self, bench: &mut BenchService) -> Result<()> {
        for task in tasks(bench.ledger())? {
            if matches!(task.state, TaskState::Open | TaskState::Running) {
                self.clear(bench, &task.id);
            }
        }
        remove(&self.keeper_dir().join("project"))
    }

    /// Whether something goes on or comes, even when nobody writes. A page alone does not count.
    fn has_work(&self, l: &Ledger) -> Result<bool> {
        let is_at_work = !self.live.is_empty() || self.call.is_some();
        let waits = |last: Session| last.wake_at.is_some();
        let all = self.config.tools.accounts()?;
        Ok(is_at_work || is_work_open(l, &all)? || last_whole_wake(l)?.is_some_and(waits))
    }

    fn keep_awake(&mut self, is_needed: bool) {
        if !is_needed {
            if let Some(mut awake) = self.awake.take() {
                let _ = awake.kill();
                let _ = awake.wait();
            }
        } else if self.awake.is_none() {
            let mut awake = Command::new("/usr/bin/caffeinate");
            awake.args(["-i", "-w", &std::process::id().to_string()]);
            self.awake = awake.spawn().ok();
        }
    }

    fn watch_silence(
        &mut self,
        bench: &mut BenchService,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        let last = self.last_pass.replace(mono);
        let slept = last.is_some_and(|last| mono.saturating_sub(last) > SLEPT);
        if let Some(call) = self.call.as_mut().filter(|_| slept) {
            call.started = mono;
        }
        for live in self.live.values_mut() {
            let written = fs::metadata(&live.handle.raw_stdout).map_or(0, |m| m.len());
            if written != live.written {
                live.silence_said = false;
            }
            if slept || written != live.written {
                live.written = written;
                live.grew_at = mono;
            }
        }
        // A silent worker holds up nobody, and the keeper is told of it.
        let is_stuck = |l: &&Live| l.session.role == Role::Keeper && l.is_silent(mono, TOO_LONG);
        let stuck = self.live.values().find(is_stuck);
        if let Some(id) = stuck.map(|l| l.session.id.clone()) {
            self.end_session(bench, &id, Over::Hx(SessionEnd::Silent), now)?;
        }
        Ok(())
    }

    /// `true` when there is a reason for a keeper, even if none could be started.
    fn start_keeper(
        &mut self,
        bench: &mut BenchService,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<bool> {
        if self.keeper_runs() {
            return Ok(false);
        }
        let is_new = |l: &&Live| !l.silence_said && l.is_silent(mono, SILENT);
        let silent = self.live.values().filter(is_new);
        let mut too_long: Vec<String> = silent
            .filter_map(|l| l.session.task.as_ref())
            .map(|task| format!("{task} has said nothing for a long time"))
            .collect();
        let call = self.call.as_ref();
        if let Some(call) = call.filter(|c| !c.length_said && c.is_long(mono)) {
            let words = "the instrument has been at work for a long time on";
            too_long.push(format!("{words} {}", call.version));
        }
        let all = self.config.tools.accounts()?;
        let Some(why) = wake_reason(bench.ledger(), &all, &too_long, now)? else {
            return Ok(false);
        };
        let before = last_keeper(bench.ledger())?;
        let named = before.and_then(|last| last.next_keeper);
        let mut want = named.as_deref().and_then(Want::read);
        let mut account = self.take_account(want.as_ref(), now)?;
        // The owner is always heard: while that one cannot be used, any other serves.
        if account.is_none() && want.take().is_some() {
            account = self.take_account(None, now)?;
        }
        let Some(account) = account else {
            return Ok(true);
        };
        let session = Session {
            why: Some(why),
            next_keeper: named,
            ..new_session(bench, Role::Keeper, account, want)?
        };
        if self.start(bench, session, None, now, mono)? {
            for live in self.live.values_mut() {
                live.silence_said |= live.is_silent(mono, SILENT);
            }
            if let Some(call) = &mut self.call {
                call.length_said |= call.is_long(mono);
            }
        }
        Ok(true)
    }

    /// One in each pass: a start takes seconds, and nobody is answered meanwhile.
    fn start_workers(
        &mut self,
        bench: &mut BenchService,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<()> {
        for task in tasks(bench.ledger())? {
            if task.state != TaskState::Open {
                continue;
            }
            let want = task.model.as_deref().and_then(Want::read);
            let Some(account) = self.take_account(want.as_ref(), now)? else {
                continue;
            };
            let session = Session {
                task: Some(task.id.clone()),
                ..new_session(bench, Role::Worker, account, want)?
            };
            if self.start(bench, session, Some(task), now, mono)? {
                break;
            }
        }
        Ok(())
    }

    fn keeper_runs(&self) -> bool {
        self.live.values().any(|l| l.session.role == Role::Keeper)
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
        bench: &mut BenchService,
        mut session: Session,
        task: Option<Task>,
        now: DateTime<Utc>,
        mono: StdDuration,
    ) -> Result<bool> {
        // Without the wall nothing starts, now or later: this ends the supervisor.
        check_wall(&self.config.root)?;
        let launched = match self.launch(bench, &mut session, task.as_ref(), now) {
            Ok(Some(launched)) => launched,
            // Paid usage is on: the task has not failed, and the next pass takes another account.
            Ok(None) => return Ok(false),
            Err(e) => {
                self.note_failed_start(bench, session, plain(e), now)?;
                if let Some(task) = task {
                    let id = task.id.clone();
                    if self.put_back(bench, task)? {
                        self.clear(bench, &id);
                    }
                }
                return Ok(false);
            }
        };
        record(bench, "session.changed", &session)?;
        match task {
            Some(mut task) => {
                task.state = TaskState::Running;
                task.why = None;
                record(bench, "task.changed", &task)?;
            }
            None => self.told = last_of_owner(&messages(bench.ledger())?),
        }
        let (adapter, handle, folder) = launched;
        let live = Live {
            session,
            adapter,
            handle,
            folder,
            written: 0,
            grew_at: mono,
            silence_said: false,
        };
        self.live.insert(live.session.id.clone(), live);
        Ok(true)
    }

    fn note_failed_start(
        &self,
        bench: &mut BenchService,
        mut session: Session,
        words: String,
        now: DateTime<Utc>,
    ) -> Result<()> {
        session.state = SessionState::Ended;
        session.end = Some(SessionEnd::Failed);
        session.words = Some(words);
        self.config.tools.change(&session.account, &mut |account| {
            let model = session.model.as_deref().unwrap_or_default();
            after(account, model, now, SessionEnd::Failed, None, &[], now);
        })?;
        forget_who_failed(&mut session);
        record(bench, "session.changed", &session)
    }

    /// `None` when the account would cost more than its plan.
    fn launch(
        &self,
        bench: &BenchService,
        session: &mut Session,
        task: Option<&Task>,
        now: DateTime<Utc>,
    ) -> Result<Option<Launched>> {
        let tools = &self.config.tools;
        let dir = self.session_dir(bench, &session.id);
        fresh_dir(&dir)?;
        let folder = self.config.work.join(task.map_or("keeper", |t| &t.id));
        fs::create_dir_all(&folder)?;
        let wall = dir.join("wall.sb");
        self.wall_of_session(bench, session, task, &folder)?
            .write(&wall)?;

        let mut account = tools.change(&session.account, &mut |account| {
            account.limits.last_start = Some(now);
        })?;
        let adapter = tools.adapter(&account, &wall)?;
        let checked = adapter.preflight();
        session.tool_version = checked.tool_version.unwrap_or(session.tool_version.clone());
        if !checked.ok {
            let reason = checked.reason.map(|r| r.to_string());
            let words = checked.detail.or(reason).unwrap_or_default();
            return Err(refused(&words));
        }
        if account.is_unread(now) {
            let answer = adapter.probe_quota();
            account = tools.change(&session.account, &mut |account| match &answer {
                Ok(answer) => note_limits(account, answer, now),
                // Without an answer the last one counts: it is asked again in ten minutes.
                Err(_) if account.limits.is_paid => account.limits.read_at = Some(now),
                Err(_) => {}
            })?;
            if account.limits.is_paid {
                return Ok(None);
            }
        }

        // Only now: a copy of the project can take long.
        let (cwd, prompt) = match task {
            Some(task) => (
                folder.join("project"),
                self.worker_folder(bench, &folder, task)?,
            ),
            None => (folder.clone(), self.keeper_folder(bench, &folder, session)?),
        };
        ask::prepare(&folder, &self.config.ask_program)?;
        fs::write(dir.join("prompt.md"), prompt)?;
        let mut handle = adapter.start(&LegStartSpec {
            leg: session.id.clone(),
            question: String::new(),
            tool: adapter.tool_name().to_string(),
            model: session.model.clone().unwrap_or_default(),
            clone: cwd,
            brief: dir.join("prompt.md"),
            raw_dir: dir.join("raw"),
            ceilings: LegCeilings::default(),
            pack_env: BTreeMap::new(),
        })?;
        // From here on a crash must find the process.
        if let Err(e) = note_leader(&dir, handle.pgid) {
            let _ = adapter.stop(&mut handle, StopReason::OwnerStop);
            return Err(e);
        }
        Ok(Some((adapter, handle, folder)))
    }

    fn wall_of_session(
        &self,
        bench: &BenchService,
        session: &Session,
        task: Option<&Task>,
        folder: &Path,
    ) -> Result<Wall> {
        let instruments = bench.home_dir().join("instruments");
        let readable = match task {
            None => vec![instruments],
            Some(task) if task.no_instrument => vec![],
            Some(_) => instrument_in_use(bench.ledger())?
                .map(|o| instruments.join(o.id))
                .into_iter()
                .collect(),
        };
        let account = self.config.root.join("accounts").join(&session.account);
        Ok(self.wall(vec![account, folder.to_path_buf()], readable))
    }

    /// The wall around whatever hx starts for this goal: `open` may be changed, `readable` read.
    pub(crate) fn wall(&self, open: Vec<PathBuf>, readable: Vec<PathBuf>) -> Wall {
        let programs = ["hx", "hx-ask-goal"];
        Wall {
            root: self.config.root.clone(),
            project: self.config.project.clone(),
            open,
            readable,
            own_programs: programs
                .map(|name| self.config.ask_program.with_file_name(name))
                .to_vec(),
        }
    }

    /// The folder of a worker, and its prompt. One that is there already goes on as it is: what git
    /// ignores would not be in a new copy.
    fn worker_folder(&self, bench: &BenchService, folder: &Path, task: &Task) -> Result<String> {
        if fs::symlink_metadata(folder.join("project")).is_err() {
            self.versions.copy(&task.from, &folder.join("project"))?;
        }
        let ledger = bench.ledger();
        let cut_off = versions(ledger)?.iter().any(|v| v.task == task.id);
        let instrument = match task.no_instrument {
            true => None,
            false => instrument_in_use(ledger)?,
        };
        let instrument = instrument.map(|o| (instrument_dir(bench, &o.id), o.text));
        let instrument = instrument
            .as_ref()
            .map(|(dir, text)| (dir.as_path(), &**text));
        Ok(worker_prompt(&task.text, cut_off, instrument))
    }

    /// The folder of the keeper, with a new copy of the project, and its prompt.
    fn keeper_folder(
        &self,
        bench: &BenchService,
        folder: &Path,
        session: &Session,
    ) -> Result<String> {
        let ledger = bench.ledger();
        remove(&folder.join("project"))?;
        self.versions.copy(START, &folder.join("project"))?;
        fs::create_dir_all(folder.join("instrument"))?;
        if fs::symlink_metadata(folder.join("notes.md")).is_err() {
            fs::write(folder.join("notes.md"), "")?;
        }
        let goal = load_charter(ledger, GOAL)?.1.goal.statement;
        let said = messages(ledger)?;
        let since = session.why.as_deref().unwrap_or_default();
        Ok(keeper_prompt(&goal, &self.config.project, &said, since))
    }

    /// Ends every session and what the sessions left running, puts the tasks back, and ends the call
    /// of the instrument, which is made again when the goal goes on. A page that runs stays.
    fn stop_all(&mut self, bench: &mut BenchService, now: DateTime<Utc>) -> bool {
        let mut gone = self.stop_calls(bench);
        for id in self.live.keys().cloned().collect::<Vec<_>>() {
            let ended = self.end_session(bench, &id, Over::Hx(SessionEnd::Stopped), now);
            gone &= ended.unwrap_or(false);
        }
        end_leftovers(&self.config.work, self.page.group());
        self.keep_awake(false);
        gone
    }

    fn session_dir(&self, bench: &BenchService, id: &str) -> PathBuf {
        bench.home_dir().join("sessions").join(id)
    }

    pub(crate) fn keeper_dir(&self) -> PathBuf {
        self.config.work.join("keeper")
    }
}

/// A session that runs, and its work folder.
type Launched = (Box<dyn Adapter>, SessionHandle, PathBuf);

impl Live {
    fn is_silent(&self, mono: StdDuration, how_long: StdDuration) -> bool {
        mono.saturating_sub(self.grew_at) >= how_long
    }
}

fn new_session(
    bench: &BenchService,
    role: Role,
    account: String,
    want: Option<Want>,
) -> Result<Session> {
    Ok(Session {
        id: next_id(bench.ledger(), "w")?,
        role,
        task: None,
        account,
        model: want.and_then(|w| w.model),
        tool_version: "unknown".to_string(),
        why: None,
        state: SessionState::Started,
        end: None,
        words: None,
        wake_at: None,
        next_keeper: None,
        started_at: DateTime::UNIX_EPOCH,
        ended_at: None,
    })
}

/// When a keeper failed as the one that it was asked to be, that is not asked for again: the owner
/// would wait for one more failure each time.
fn forget_who_failed(session: &mut Session) {
    let named = session.next_keeper.as_deref().and_then(Want::read);
    let was_it = |w: Want| w.fits(&session.account) && w.model == session.model;
    if session.end == Some(SessionEnd::Failed) && named.is_some_and(was_it) {
        session.next_keeper = None;
    }
}

/// Why the keeper has to be woken, in one line: what has happened since the start of its last
/// session that ended by itself. `all` are the accounts, and `too_long` the sentences on what has
/// gone on for too long.
pub fn wake_reason(
    l: &Ledger,
    all: &[Account],
    too_long: &[String],
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let why = what_happened(l, all, too_long, now)?;
    let last = last_keeper(l)?.filter(|s| s.end != Some(SessionEnd::Ended));
    let (Some(why), Some(last)) = (&why, last) else {
        return Ok(why);
    };
    // Its notes do not say what that one has done already.
    if last.end != Some(SessionEnd::Failed) {
        return Ok(Some(format!("{why}; your last session was cut off")));
    }
    let model = last.model.map(|m| format!("/{m}")).unwrap_or_default();
    let who = format!("{}{model}", last.account);
    let words = last.words.unwrap_or_default().replace('\n', " ");
    Ok(Some(format!(
        "{why}; your last session, as {who}, failed: {words}"
    )))
}

fn last_keeper(l: &Ledger) -> Result<Option<Session>> {
    let mut all = sessions(l)?.into_iter();
    Ok(all.rfind(|s| s.role == Role::Keeper))
}

fn what_happened(
    l: &Ledger,
    all: &[Account],
    too_long: &[String],
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let Some(last) = last_whole_wake(l)? else {
        return Ok(Some("the owner has just given you this goal".to_string()));
    };
    let since = last.started_at;
    let mut why = Vec::new();
    let mut said = messages(l)?;
    said.retain(|m| m.at >= since);
    if said.iter().any(|m| m.who == Who::Owner) {
        why.push("the owner wrote".to_string());
    }
    let mut running = Vec::new();
    for task in tasks(l)? {
        if task.state == TaskState::Running {
            running.push(task.id);
        } else if task.state == TaskState::Ended && task.at >= since {
            why.push(format!("{} ended", task.id));
        }
    }
    let versions = versions(l)?;
    let measures = versions
        .iter()
        .flat_map(|v| v.measures.iter().map(move |m| (v, m)));
    for (version, measure) in measures {
        let id = &version.id;
        // The keeper ended the others itself, and a worker that is at work reads its own.
        let is_news = measure.ended_by_itself() && !running.contains(&version.task);
        if is_news && measure.at.is_some_and(|at| at >= since) {
            why.push(format!("{id} was measured: {}", measure.line()));
        } else if measure.end.is_none() && measure.asked_at.is_some_and(|at| at >= since) {
            why.push(format!("the instrument says of {id}: {}", measure.line()));
        }
    }
    why.extend_from_slice(too_long);
    if last.wake_at.is_some_and(|at| at <= now) {
        why.push("the time you asked for has come".to_string());
    }
    if !why.is_empty() {
        return Ok(Some(why.join("; ")));
    }

    let something_comes = last.wake_at.is_some() || is_work_open(l, all)?;
    let said_so = last.why.is_some_and(|why| why.starts_with(NOTHING_PLANNED));
    let gave = said.iter().any(|m| m.result.is_some());
    Ok((!something_comes && !said_so && !gave).then(|| NOTHING_PLANNED.to_string()))
}

/// Whether a task or a measure goes on or comes. A task that names an account which only the owner
/// can make usable again does not come: the keeper has to hear of it.
fn is_work_open(l: &Ledger, all: &[Account]) -> Result<bool> {
    let want = |t: &Task| t.model.as_deref().and_then(Want::read);
    let is_open = |t: &Task| match t.state {
        TaskState::Running => true,
        TaskState::Open => want(t).is_none_or(|want| want.can_be_met(all)),
        TaskState::Ended | TaskState::Stopped => false,
    };
    let is_measured = |v: &Version| v.measures.iter().any(|m| m.end.is_none());
    Ok(tasks(l)?.iter().any(is_open) || versions(l)?.iter().any(is_measured))
}

pub(crate) fn is_open(l: &Ledger) -> Result<bool> {
    let state = l.goal_state(GOAL)?;
    Ok(matches!(state.as_deref(), Some("draft" | "active")))
}

/// Appends a record as the runner. The structs of [`hx_core::keeper`] leave the times out.
pub(crate) fn record(bench: &mut BenchService, event: &str, data: &impl Serialize) -> Result<()> {
    let data: Value = serde_json::to_value(data)?;
    bench.ledger_mut().append(event, "runner", data)?;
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

/// The last session of the keeper that ended by itself: what came before it is dealt with.
fn last_whole_wake(l: &Ledger) -> Result<Option<Session>> {
    let whole = |s: &Session| s.role == Role::Keeper && s.end == Some(SessionEnd::Ended);
    Ok(sessions(l)?.into_iter().rev().find(whole))
}

pub(crate) fn last_of_owner(messages: &[Message]) -> Option<String> {
    let mut said = messages.iter().rev();
    said.find(|m| m.who == Who::Owner).map(|m| m.id.clone())
}

fn last_words(parsed: &ParsedStream) -> Option<String> {
    let mut events = parsed.events.iter().rev();
    events.find_map(|e| match &e.kind {
        NormalEventKind::Text { text, .. } if !text.trim().is_empty() => {
            Some(truncate_str_chars(text.trim(), SAID_MAX_BYTES).to_string())
        }
        _ => None,
    })
}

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
        Ok(found) if found.is_dir() => remove_tree_force(path),
        Ok(_) => Ok(fs::remove_file(path)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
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
    end_noted(&dir.join("pid.json"));
}

/// The same for one file like `pid.json`.
pub(crate) fn end_noted(file: &Path) {
    let raw = fs::read(file).unwrap_or_default();
    let Ok(leader) = serde_json::from_slice::<Leader>(&raw) else {
        return;
    };
    // While a group lives its number is given to nobody else, so a group whose leader has gone is
    // still ours. A leader that started at another time is not.
    let now = started_at(leader.group);
    if is_process_group_alive(leader.group) && (now.is_none() || now == leader.started) {
        stop_process_group(leader.group, STOP_GRACE);
    }
    let _ = fs::remove_file(file);
}

/// When a process started, as `ps` says it.
fn started_at(pid: u32) -> Option<String> {
    let mut ps = Command::new("/bin/ps");
    ps.env("LC_ALL", "C")
        .args(["-o", "lstart=", "-p", &pid.to_string()]);
    let said = String::from_utf8(ps.output().ok()?.stdout).ok()?;
    Some(said.trim().to_string()).filter(|s| !s.is_empty())
}
