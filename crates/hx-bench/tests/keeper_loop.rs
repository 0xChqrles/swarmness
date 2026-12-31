//! The loop of a goal with a keeper and workers (`docs/spec/keeper.md`,
//! `docs/spec/accounts.md`).
//!
//! The test plays every agent: a session is a sleeping process, and it ends when the test says how.
//! Everything else is real: git, the programs of the instruments, and the one behind `./ask`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, TimeDelta, Utc};
use hx_adapters::accounts::{
    usual_effort, Account, KeeperChoice, Limits, Model, Tools, Window, BILLED, FIVE_HOURS,
    NO_NUMBER, STOPPED_EARLY, WEEK,
};
use hx_adapters::adapter::Adapter;
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::types::{
    LegStartSpec, LimitWhat, Models, NormalEvent, NormalEventKind, ParsedStream, PreflightOutcome,
    ProviderKind, QuotaProbeRow, SessionHandle, PAID_USAGE,
};
use hx_adapters::{
    is_process_group_alive, parse_claude_stream, spawn_in_process_group, stop_process_group,
    AdapterError,
};
use hx_bench::ask::{parse, Reply, Request};
use hx_bench::common::Result as BenchResult;
use hx_bench::control::{apply_owner_decision, send_owner_command, OwnerCommand, OwnerDecision};
use hx_bench::engine::{self, Engine};
use hx_bench::goal::{is_at_work, open_goal, Opened};
use hx_bench::images::Images;
use hx_bench::keeper_loop::{run_goal, wake_reason, KeeperConfig, DISK_LEFT};
use hx_bench::notices::{end_look, note_look, turn, Notify};
use hx_core::keeper::*;
use hx_core::{load_charter, record_charter, reopen_charter, start_charter, CharterState, Ledger};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tempfile::TempDir;

// --- the agents ----------------------------------------------------------------------------------

/// How the test lets a session end: `end` beside its stream.
#[derive(Default, Serialize, Deserialize)]
struct Played {
    exit_code: i32,
    events: Vec<NormalEventKind>,
    auth_error: Option<String>,
    models: Models,
}

struct Player {
    vendor: ProviderKind,
    /// What the vendor says when it is asked about the limits.
    limits: Vec<QuotaProbeRow>,
    reads: Arc<Reads>,
    clock: Arc<TestClock>,
}

/// The questions to the tools about their limits.
#[derive(Default)]
struct Reads {
    count: AtomicUsize,
    /// None gives an answer.
    fail: AtomicBool,
    /// While a test holds it, none is answered.
    is_slow: Mutex<()>,
}

fn end_file(handle: &SessionHandle) -> PathBuf {
    handle.raw_stdout.with_file_name("end")
}

impl Adapter for Player {
    fn tool_name(&self) -> &str {
        self.vendor.as_str()
    }

    fn preflight(&self) -> PreflightOutcome {
        PreflightOutcome::ok(self.tool_name(), "1.2.3", self.clock.now())
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>, AdapterError> {
        let _waits = self.reads.is_slow.lock().unwrap();
        self.reads.count.fetch_add(1, Ordering::SeqCst);
        match self.reads.fail.load(Ordering::SeqCst) {
            true => Err(AdapterError::ProbeFailed("no answer".to_string())),
            false => Ok(self.limits.clone()),
        }
    }

    fn start(&self, spec: &LegStartSpec) -> Result<SessionHandle, AdapterError> {
        if spec.model == "no-such-model" {
            return Err(AdapterError::SpawnFailed("no such model".into()));
        }
        fs::create_dir_all(&spec.raw_dir)?;
        let raw_stdout = spec.raw_dir.join("stdout.jsonl");
        let raw_stderr = spec.raw_dir.join("stderr.txt");
        fs::write(&raw_stdout, "")?;
        fs::write(&raw_stderr, "")?;
        let child = match spec.model.as_str() {
            // It takes its time to end.
            "slow" => {
                let sleeps = "exec 2>&-; trap 'sleep 0.7; exit' TERM; while :; do sleep 0.05; done";
                spawn_in_process_group(Command::new("/bin/sh").args(["-c", sleeps]))?
            }
            _ => spawn_in_process_group(Command::new("/bin/sleep").arg("300"))?,
        };
        Ok(SessionHandle {
            tool_version: "1.2.3".to_string(),
            pid: child.id(),
            pgid: child.id(),
            raw_stdout,
            raw_stderr,
            started_at: self.clock.now(),
            exit_code: None,
            signal: None,
        })
    }

    fn events(&self, handle: &SessionHandle) -> Result<ParsedStream, AdapterError> {
        let stream = fs::read_to_string(&handle.raw_stdout)?;
        let quota_samples = match self.vendor {
            ProviderKind::Claude => {
                parse_claude_stream(&stream, "", None, None, &*self.clock).quota_samples
            }
            _ => Vec::new(),
        };
        let Ok(raw) = fs::read(end_file(handle)) else {
            return Ok(ParsedStream {
                quota_samples,
                ..ParsedStream::default()
            });
        };
        let played: Played = serde_json::from_slice(&raw)?;
        let at = self.clock.now();
        let events = played.events.into_iter().enumerate();
        Ok(ParsedStream {
            events: events
                .map(|(n, kind)| NormalEvent::new(n as u64, at, kind))
                .collect(),
            auth_error: played.auth_error,
            models: played.models,
            quota_samples,
            ..ParsedStream::default()
        })
    }

    fn stop(&self, handle: &mut SessionHandle) -> Result<(), AdapterError> {
        stop_process_group(handle.pgid, StdDuration::from_secs(1));
        Ok(())
    }

    fn try_wait(&self, handle: &mut SessionHandle) -> Result<bool, AdapterError> {
        let Ok(raw) = fs::read(end_file(handle)) else {
            return Ok(false);
        };
        let played: Played = serde_json::from_slice(&raw)?;
        handle.exit_code = Some(played.exit_code);
        Ok(true)
    }
}

struct FakeTools {
    /// The accounts for which usage beyond the plan is on.
    paid: Mutex<Vec<String>>,
    /// How much of the 5 hours is used, for an account whose tool says it.
    used: Mutex<BTreeMap<String, f64>>,
    reads: Arc<Reads>,
    accounts: Mutex<Vec<Account>>,
    choice: Mutex<Option<KeeperChoice>>,
    /// What the last adapter was made with.
    effort: Mutex<Option<String>>,
    /// While a test holds it, no tool says which models it has.
    is_slow: Mutex<()>,
    /// The accounts whose tool says that they are signed in, when it is asked again.
    back: Mutex<Vec<String>>,
    /// The owner takes this account away while a session of it is being started.
    taken_at_start: Mutex<Option<String>>,
    /// They connect another one in its place meanwhile, and it has the same number.
    is_swapped_at_start: AtomicBool,
    clock: Arc<TestClock>,
}

impl Tools for FakeTools {
    fn all(&self) -> Result<Vec<Account>, AdapterError> {
        Ok(self.accounts.lock().unwrap().clone())
    }

    fn keeper_choice(&self) -> Result<Option<KeeperChoice>, AdapterError> {
        Ok(self.choice.lock().unwrap().clone())
    }

    fn adapter(&self, a: &Account, effort: Option<&str>) -> Result<Box<dyn Adapter>, AdapterError> {
        *self.effort.lock().unwrap() = effort.map(str::to_string);
        if self.taken_at_start.lock().unwrap().as_ref() == Some(&a.id) {
            self.change(&a.id, &mut |a| a.selected = false)?;
        }
        if self.is_swapped_at_start.swap(false, Ordering::SeqCst) {
            self.change(&a.id, &mut |a| a.signed_in_at = Some(self.clock.now()))?;
        }
        let row = |window: &str, used_fraction| QuotaProbeRow {
            provider: a.vendor.to_string(),
            window: window.to_string(),
            used_fraction,
            resets_at: None,
            window_duration_secs: None,
            source: "test".to_string(),
            observed_at: self.clock.now(),
        };
        let is_paid = self.paid.lock().unwrap().contains(&a.id);
        let used = self.used.lock().unwrap().get(&a.id).copied();
        let used = used.map(|used| row(FIVE_HOURS, Some(used)));
        let paid = is_paid.then(|| row(PAID_USAGE, None));
        Ok(Box::new(Player {
            vendor: a.vendor,
            limits: paid.into_iter().chain(used).collect(),
            reads: self.reads.clone(),
            clock: self.clock.clone(),
        }))
    }

    fn models(&self, a: &Account) -> Result<Vec<Model>, AdapterError> {
        let _waits = self.is_slow.lock().unwrap();
        if a.vendor == ProviderKind::Codex {
            let why = "codex app-server timed out after 30s".to_string();
            return Err(AdapterError::ProbeFailed(why));
        }
        let model = |name: &str, shown: &str, efforts: &[&str]| Model {
            name: name.to_string(),
            shown: shown.to_string(),
            efforts: efforts.iter().map(|e| e.to_string()).collect(),
        };
        Ok(vec![
            model("big", "Big 5", &["low", "high"]),
            model("old", "old", &[]),
        ])
    }

    fn is_signed_in(&self, a: &Account) -> Result<bool, AdapterError> {
        Ok(self.back.lock().unwrap().contains(&a.id))
    }

    fn change(&self, id: &str, how: &mut dyn FnMut(&mut Account)) -> Result<Account, AdapterError> {
        let mut all = self.accounts.lock().unwrap();
        let account = all.iter_mut().find(|a| a.id == id).unwrap();
        how(account);
        Ok(account.clone())
    }
}

#[derive(Default)]
struct Disk {
    is_full: AtomicBool,
}

impl engine::Disk for Disk {
    fn free(&self, _: &Path) -> BenchResult<u64> {
        let is_full = self.is_full.load(Ordering::SeqCst);
        Ok(if is_full { 1 } else { 2 * DISK_LEFT })
    }
}

/// What the owner would have been shown.
#[derive(Default, Clone)]
struct Shown(Arc<Mutex<Vec<String>>>);

impl Notify for Shown {
    fn show(&self, title: &str, text: &str) {
        self.0.lock().unwrap().push(format!("{title}: {text}"));
    }
}

// --- the rig -------------------------------------------------------------------------------------

/// One test after the other: here many engines share one process, and what one of them starts can
/// inherit the pipe that another is just making. Then that one reads it for ever.
static ALONE: Mutex<()> = Mutex::new(());

struct Rig {
    tmp: Arc<TempDir>,
    alone: Rc<MutexGuard<'static, ()>>,
    project: PathBuf,
    home: PathBuf,
    work: PathBuf,
    clock: Arc<TestClock>,
    tools: Arc<FakeTools>,
    disk: Arc<Disk>,
    shown: Shown,
    sup: Option<Engine>,
}

/// It prints the number in the file `n`; the start has 4.
const NUMBER: &str = "#!/bin/sh\ncat n\n";

fn write(folder: &Path, name: &str, text: &str) {
    let file = folder.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn program(file: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(file, text).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Rig {
    fn new(accounts: &[&str]) -> Self {
        Self::opened(accounts, Opened::Started)
    }

    /// A goal that the owner and the keeper still work out.
    fn talked(accounts: &[&str]) -> Self {
        Self::opened(accounts, Opened::Draft)
    }

    fn opened(accounts: &[&str], opened: Opened) -> Self {
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = TempDir::new().unwrap();
        let top = fs::canonicalize(tmp.path()).unwrap();
        let root = top.join("root");
        fs::create_dir_all(&root).unwrap();
        // Near the time that the ledger stamps.
        let clock = Arc::new(TestClock::new(Utc::now()));
        let account = |id: &&str| Account {
            id: id.to_string(),
            vendor: match id.split_once('-').unwrap().0 {
                "claude" => ProviderKind::Claude,
                "codex" => ProviderKind::Codex,
                _ => ProviderKind::Agy,
            },
            signed_in: true,
            signed_in_at: None,
            signed_out_at: None,
            already_here: false,
            selected: true,
            stop: false,
            removal: None,
            name: None,
            limits: Limits::default(),
        };
        let tools = Arc::new(FakeTools {
            paid: Mutex::default(),
            used: Mutex::default(),
            reads: Arc::default(),
            choice: Mutex::default(),
            effort: Mutex::default(),
            is_slow: Mutex::default(),
            back: Mutex::default(),
            taken_at_start: Mutex::default(),
            is_swapped_at_start: AtomicBool::default(),
            accounts: Mutex::new(accounts.iter().map(account).collect()),
            clock: clock.clone(),
        });
        let (tmp, alone) = (Arc::new(tmp), Rc::new(alone));
        Self::goal(tmp, alone, "shop", clock, tools, opened)
    }

    /// A draft in another project after that rig. This account can start nothing for an hour.
    fn draft_beside(before: Self, project: &str, closed: &str) -> Self {
        let (clock, tools) = (before.clock.clone(), before.tools.clone());
        let (tmp, alone) = (before.tmp.clone(), before.alone.clone());
        drop(before);
        let r = Self::goal(tmp, alone, project, clock, tools, Opened::Draft);
        if r.tools
            .accounts
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.id == closed)
        {
            r.close_account(closed, "", r.clock.now() + Duration::hours(1));
        }
        r
    }

    /// Another goal of the same owner, with the same accounts.
    fn beside(&self, project: &str) -> Self {
        let (clock, tools) = (self.clock.clone(), self.tools.clone());
        let (tmp, alone) = (self.tmp.clone(), self.alone.clone());
        Self::goal(tmp, alone, project, clock, tools, Opened::Started)
    }

    fn goal(
        tmp: Arc<TempDir>,
        alone: Rc<MutexGuard<'static, ()>>,
        project: &str,
        clock: Arc<TestClock>,
        tools: Arc<FakeTools>,
        opened: Opened,
    ) -> Self {
        let top = fs::canonicalize(tmp.path()).unwrap();
        let (root, project) = (top.join("root"), top.join(project));
        write(&project, "n", "4\n");
        write(&project, ".gitignore", "cache/\n");
        let words = "Make it better.";
        let home = open_goal(&root, &project, words, &Images::new(), opened).unwrap();
        let work = root
            .join("work")
            .join(home.strip_prefix(root.join("goals")).unwrap());
        let mut rig = Self {
            tmp,
            alone,
            project,
            home,
            work,
            clock,
            tools,
            disk: Arc::default(),
            shown: Shown::default(),
            sup: None,
        };
        rig.start();
        rig
    }

    fn top(&self) -> PathBuf {
        fs::canonicalize(self.tmp.path()).unwrap()
    }

    /// The folder of hx.
    fn root(&self) -> PathBuf {
        self.top().join("root")
    }

    /// What was shown since the last time.
    fn shown(&self) -> Vec<String> {
        std::mem::take(&mut *self.shown.0.lock().unwrap())
    }

    /// Starts an engine. One that was there is gone without a word, as after a crash.
    fn start(&mut self) {
        self.sup = None;
        let sup = Engine::start(&self.home, self.clock.clone(), self.disk.clone()).unwrap();
        let config = KeeperConfig {
            root: self.root(),
            work: self.work.clone(),
            project: self.project.clone(),
            tools: self.tools.clone(),
            ask_program: PathBuf::from(env!("CARGO_BIN_EXE_hx-ask-goal")),
            notify: Box::new(self.shown.clone()),
        };
        self.sup = Some(sup.with_keeper(config).unwrap());
    }

    fn sup(&mut self) -> &mut Engine {
        self.sup.as_mut().unwrap()
    }

    fn l(&self) -> &Ledger {
        self.sup.as_ref().unwrap().ledger()
    }

    fn tick(&mut self) {
        self.sup().tick().unwrap();
    }

    /// The owner stops the goal.
    fn stop(&mut self) {
        assert!(self.sup().execute_stop().unwrap());
    }

    /// Runs the goal to its end, or as if the engine was told to end.
    fn run(&mut self, is_told_to_end: bool) {
        run_goal(self.sup(), &is_told_to_end.into()).unwrap();
    }

    /// Lets time pass as it does for a computer that is awake.
    fn pass(&mut self, minutes: i64) {
        for _ in 0..minutes {
            self.clock.advance_mins(1);
            self.tick();
        }
    }

    /// The tool of a session prints this.
    fn prints(&self, session: &Session, text: &str) {
        let raw = self.home.join("sessions").join(&session.id);
        let mut file = fs::OpenOptions::new();
        let file = file.append(true).open(raw.join("raw/stdout.jsonl"));
        file.unwrap().write_all(text.as_bytes()).unwrap();
    }

    fn sessions(&self) -> Vec<Session> {
        sessions(self.l()).unwrap()
    }

    fn live(&self) -> Vec<Session> {
        let mut all = self.sessions();
        all.retain(|s| s.state == SessionState::Started);
        all
    }

    fn keeper(&self) -> Option<Session> {
        self.live().into_iter().find(|s| s.role == Role::Keeper)
    }

    fn worker(&self, task: &str) -> Option<Session> {
        let its = |s: &Session| s.task.as_deref() == Some(task);
        self.live().into_iter().find(its)
    }

    fn task(&self, id: &str) -> Task {
        let all = tasks(self.l()).unwrap();
        all.into_iter().find(|t| t.id == id).unwrap()
    }

    fn version(&self, id: &str) -> Version {
        let all = versions(self.l()).unwrap();
        all.into_iter().find(|v| v.id == id).unwrap()
    }

    fn ends(&self, task: &str) -> Vec<(String, SessionEnd)> {
        let all = self.sessions().into_iter();
        let its = all.filter(|s| s.task.as_deref() == Some(task));
        its.filter_map(|s| Some((s.account, s.end?))).collect()
    }

    fn folder(&self, session: &Session) -> PathBuf {
        self.work.join(session.task.as_deref().unwrap_or("keeper"))
    }

    /// One session asks, and hx makes one pass. Gives the place of the answer.
    fn sends(&mut self, session: &Session, line: &[&str]) -> PathBuf {
        let words: Vec<String> = line.iter().map(|w| w.to_string()).collect();
        let folder = self.folder(session);
        let nanos = Utc::now().timestamp_nanos_opt().unwrap();
        // hx looks whether the one who asks is still there: here that is the test.
        let id = format!("{nanos}-{}", std::process::id());
        let request = Request {
            id: id.clone(),
            ask: parse(&words).unwrap(),
        };
        let raw = serde_json::to_string(&request).unwrap();
        write(&folder.join("outbox"), &format!("{id}.json"), &raw);
        self.tick();
        folder.join("inbox").join(format!("{id}.json"))
    }

    fn ask(&mut self, session: &Session, line: &[&str]) -> (bool, String) {
        let answer = self.sends(session, line);
        let reply: Reply = serde_json::from_slice(&fs::read(&answer).unwrap()).unwrap();
        assert_eq!(answer.file_stem().unwrap(), &*reply.id);
        (reply.ok, reply.text)
    }

    /// The same with the real program behind `./ask`, which gets `input`.
    fn client(&mut self, session: &Session, line: &[&str], input: &str) -> Output {
        let mut script = Command::new(self.folder(session).join("ask"));
        script
            .args(line)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut asking = script.spawn().unwrap();
        let mut pipe = asking.stdin.take().unwrap();
        pipe.write_all(input.as_bytes()).unwrap();
        drop(pipe);
        let asking = std::thread::spawn(move || asking.wait_with_output().unwrap());
        self.until("the client ends", |_| asking.is_finished());
        asking.join().unwrap()
    }

    fn asks(&mut self, session: &Session, line: &[&str]) -> String {
        let (ok, text) = self.ask(session, line);
        assert!(ok, "{line:?}: {text}");
        text
    }

    fn is_refused(&mut self, session: &Session, line: &[&str]) -> String {
        let (ok, text) = self.ask(session, line);
        assert!(!ok, "{line:?}: {text}");
        text
    }

    /// The session ends as played, and hx sees it in its next pass.
    fn end_as(&mut self, session: &Session, played: Played) {
        let raw = self.home.join("sessions").join(&session.id).join("raw");
        write(&raw, "end", &serde_json::to_string(&played).unwrap());
        self.tick();
    }

    fn end(&mut self, session: &Session, last_words: &str) {
        self.end_as(session, well(last_words));
    }

    fn end_keeper(&mut self) {
        let keeper = self.keeper().expect("a keeper runs");
        self.end(&keeper, "");
    }

    /// The first keeper opens these tasks and ends.
    fn open(&mut self, tasks: &[&[&str]]) {
        self.tick();
        let keeper = self.keeper().expect("a keeper runs");
        for task in tasks {
            let line = [&["task"], *task].concat();
            self.asks(&keeper, &line);
        }
        self.end(&keeper, "");
    }

    fn owner(&mut self, decision: OwnerDecision) -> Result<String, String> {
        apply_owner_decision(self.sup().ledger_mut(), &decision)
    }

    fn owner_says(&mut self, text: &str) {
        let text = text.to_string();
        let instead_of = None;
        self.owner(OwnerDecision::Say { text, instead_of }).unwrap();
    }

    /// The owner goes back to what they said there, and says this instead.
    fn owner_goes_back(&mut self, to: &str, text: &str) -> Result<String, String> {
        let (text, instead_of) = (text.to_string(), Some(to.to_string()));
        self.owner(OwnerDecision::Say { text, instead_of })
    }

    fn close_account(&self, id: &str, model: &str, until: DateTime<Utc>) {
        let mut all = self.tools.accounts.lock().unwrap();
        let account = all.iter_mut().find(|a| a.id == id).unwrap();
        let closed = hx_adapters::accounts::Closed {
            until,
            why: "limit reached".to_string(),
        };
        account.limits.closed.insert(model.to_string(), closed);
    }

    // The instruments.

    /// The folder in which an instrument is built.
    fn draft(&self, name: &str) -> PathBuf {
        self.work.join("keeper/instruments").join(name)
    }

    fn data(&self, name: &str) -> PathBuf {
        self.draft(name).join("data")
    }

    /// Puts an instrument with these programs in use. Gives the ID of the set.
    fn instrument(&mut self, who: &Session, name: &str, programs: &[(&str, &str)]) -> String {
        fs::create_dir_all(self.draft(name)).unwrap();
        for (file, text) in programs {
            program(&self.draft(name).join(file), text);
        }
        let said = self.asks(who, &["instrument", name, "It helps."]);
        let (id, rest) = said.split_once(' ').unwrap();
        let is_served = self.draft(name).join("serve").exists();
        assert_eq!(
            rest,
            match is_served {
                true => format!(
                    "is in use; its serve gets the address http://localhost:{}",
                    self.port(name)
                ),
                false => "is in use".to_string(),
            }
        );
        id.to_string()
    }

    /// Starts a call, and gives its ID.
    fn runs(&mut self, who: &Session, line: &[&str]) -> String {
        let said = self.asks(who, &[&["run"], line].concat());
        let id = said.split(' ').next().unwrap().to_string();
        let ask = who.task.as_ref().map_or("./ask", |_| "../ask");
        assert_eq!(
            said,
            format!("{id} is running; {ask} wait {id} waits for its end")
        );
        id
    }

    fn call(&self, id: &str) -> Call {
        let all = calls(self.l()).unwrap();
        all.into_iter().find(|c| c.id == id).unwrap()
    }

    /// How this call ends, and the line that stands for its result.
    fn ended(&mut self, id: &str) -> (String, String) {
        self.until(&format!("{id} ends"), |r| r.call(id).end.is_some());
        let call = self.call(id);
        (call.end.unwrap(), call.line.unwrap_or_default())
    }

    /// `$HX_CALL`
    fn call_dir(&self, id: &str) -> PathBuf {
        self.home.join("calls").join(id)
    }

    fn call_group(&self, id: &str) -> u32 {
        group_in(&self.call_dir(id).join(".hx"))
    }

    fn service_dir(&self, name: &str) -> PathBuf {
        self.home.join("services").join(name)
    }

    fn goes_on(&mut self) {
        fs::remove_file(self.home.join("STOP")).unwrap();
        self.tick();
    }

    fn is_over(&self) -> bool {
        self.sup.as_ref().unwrap().nothing_left_to_do()
    }

    fn until(&mut self, what: &str, is_so: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !is_so(self) {
            assert!(
                start.elapsed() < StdDuration::from_secs(60),
                "not yet: {what}"
            );
            std::thread::sleep(StdDuration::from_millis(10));
            self.tick();
        }
    }

    fn prompt(&self, session: &Session) -> String {
        let dir = self.home.join("sessions").join(&session.id);
        fs::read_to_string(dir.join("prompt.md")).unwrap()
    }

    /// What its tool has printed.
    fn record(&self, session: &Session) -> PathBuf {
        let dir = self.home.join("sessions").join(&session.id);
        dir.join("raw/stdout.jsonl")
    }

    fn port(&self, name: &str) -> u16 {
        let raw = fs::read(self.home.join("goal.json")).unwrap();
        let goal: GoalFile = serde_json::from_slice(&raw).unwrap();
        goal.ports[name]
    }

    /// What a service made of [`SERVE`] answers to one line, while hx makes its passes.
    fn service_says(&mut self, name: &str, line: &str) -> String {
        let (port, line) = (self.port(name), format!("{line}\n"));
        let asking = std::thread::spawn(move || loop {
            if let Ok(mut page) = TcpStream::connect(("127.0.0.1", port)) {
                let mut said = String::new();
                let sent = page.write_all(line.as_bytes());
                if sent.is_ok() && page.read_to_string(&mut said).is_ok() && !said.is_empty() {
                    return said;
                }
            }
            std::thread::sleep(StdDuration::from_millis(20));
        });
        self.until("the service answers", |_| asking.is_finished());
        asking.join().unwrap()
    }
}

impl Drop for Rig {
    /// Nothing that a test started outlives it.
    fn drop(&mut self) {
        if let Some(sup) = &mut self.sup {
            let _ = run_goal(sup, &true.into());
        }
    }
}

fn text(words: &str) -> NormalEventKind {
    NormalEventKind::Text {
        chars: words.len(),
        text: words.to_string(),
    }
}

fn well(last_words: &str) -> Played {
    Played {
        events: vec![text(last_words)],
        ..Played::default()
    }
}

fn limit(until: DateTime<Utc>) -> Played {
    Played {
        exit_code: 1,
        events: vec![
            text("I begin."),
            NormalEventKind::Limit {
                what: LimitWhat::Quota,
                window: None,
                used: None,
                resets_at: Some(until),
                raw_text: "you have used it up".to_string(),
            },
        ],
        ..Played::default()
    }
}

fn signed_out() -> Played {
    Played {
        exit_code: 1,
        auth_error: Some("please sign in".to_string()),
        ..Played::default()
    }
}

fn broken() -> Played {
    Played {
        exit_code: 1,
        ..Played::default()
    }
}

fn pid_of(rig: &Rig, session: &Session) -> u32 {
    group_in(&rig.home.join("sessions").join(&session.id))
}

fn group_in(dir: &Path) -> u32 {
    let raw = fs::read(dir.join("pid.json")).unwrap();
    let leader: Value = serde_json::from_slice(&raw).unwrap();
    leader["group"].as_u64().unwrap() as u32
}

// --- the talk before the start --------------------------------------------------------------------

impl Rig {
    /// The keeper waits for the owner, who writes this. What the wait prints, with the real client.
    fn answers(&mut self, keeper: &Session, text: &str) -> String {
        let mut asking = Command::new(self.folder(keeper).join("ask"));
        let asking = asking.args(["wait", "owner"]).stdout(Stdio::piped());
        let asking = asking.spawn().unwrap();
        let sign = self.home.join("owners-turn");
        self.until("the keeper waits", |_| sign.exists());
        self.owner_says(text);
        let asking = std::thread::spawn(move || asking.wait_with_output().unwrap());
        self.until("it hears the owner", |_| asking.is_finished());
        assert!(!sign.exists());
        String::from_utf8(asking.join().unwrap().stdout).unwrap()
    }

    fn starts_it(&mut self, goal: &str, text: Option<&str>) -> Result<String, String> {
        let (goal, text) = (goal.to_string(), text.map(str::to_string));
        self.owner(OwnerDecision::Start { goal, text })
    }

    fn goal_file(&self) -> Option<String> {
        fs::read_to_string(self.work.join("keeper/goal.md")).ok()
    }
}

#[test]
fn before_the_start_the_keeper_only_talks() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
    let prompt = r.prompt(&keeper);
    for part in [
        "owner: Make it better.\n",
        "`goal.md`",
        "./ask wait owner",
        "`/start`",
        "Do not fake numbers",
        &r.project.display().to_string(),
    ] {
        assert!(prompt.contains(part), "no {part} in {prompt}");
    }
    for part in [
        "The goal: ",
        "./ask task",
        "./ask run",
        "./ask give",
        "instruments/",
    ] {
        assert!(!prompt.contains(part), "{part} in {prompt}");
    }
    // Nothing is copied before the work begins.
    assert!(!r.work.join("keeper/project").exists());
    assert_eq!(versions(r.l()).unwrap(), []);

    let lines: [&[&str]; 7] = [
        &["task", "Write it."],
        &["run", "bench"],
        &["instrument", "bench", "It counts."],
        &["give", "t0", "Here."],
        &["status", "Half is done."],
        &["stop", "t1", "wrong"],
        &["stop", "c1", "wrong"],
    ];
    for line in lines {
        let why = r.is_refused(&keeper, line);
        assert!(why.contains("the owner types /start"), "{line:?}: {why}");
    }
    assert!(r.asks(&keeper, &["look"]).contains("claude-1"));
    r.asks(&keeper, &["say", "What is wrong with it?"]);
    r.asks(&keeper, &["wait", "12h"]);
    assert!(r.asks(&keeper, &["keeper", "claude"]).contains("claude"));
    assert_eq!(tasks(r.l()).unwrap(), []);
}

/// One session hears one answer after the other. Meanwhile it is the owner's turn, and nothing holds
/// up the computer.
#[test]
fn the_keeper_stays_in_the_talk() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert!(r.sup().keeps_awake());
    r.asks(&keeper, &["say", "Faster or smaller?"]);
    assert_eq!(
        r.answers(&keeper, "Faster."),
        "The owner wrote: \"Faster.\"\n"
    );
    assert!(r.sup().keeps_awake());
    r.asks(&keeper, &["say", "How fast?"]);
    // What was written before it waits is there at once.
    r.owner_says("Twice.");
    let twice = "The owner wrote: \"Twice.\"";
    assert_eq!(r.asks(&keeper, &["wait", "owner"]), twice);
    // The answer lies there and nobody has read it: the tool had ended the command. The next one says
    // it again.
    assert_eq!(r.asks(&keeper, &["wait", "owner"]), twice);
    let inbox = r.folder(&keeper).join("inbox");
    for answer in fs::read_dir(&inbox).unwrap() {
        fs::remove_file(answer.unwrap().path()).unwrap();
    }

    // Two hours of silence would end any other keeper. Here half an hour is enough, and it is told.
    let answer = r.sends(&keeper, &["wait", "owner"]);
    assert!(!answer.exists() && !r.sup().keeps_awake());
    r.pass(28);
    assert!(!answer.exists());
    r.pass(4);
    let said = fs::read_to_string(&answer).unwrap();
    assert!(said.contains("nobody has written for 30 minutes"), "{said}");
    r.end(&keeper, "");
    // It has heard all of it: nothing starts another one before they write.
    r.pass(3);
    assert_eq!(r.keeper(), None);
    r.owner_says("Still there?");
    r.tick();
    let next = r.keeper().unwrap();
    assert_eq!(next.why.as_deref(), Some("the owner wrote"));
    let talk = "you: How fast?\nowner: Twice.\nowner: Still there?\n";
    assert!(r.prompt(&next).contains(talk));
}

/// The keeper answers and waits in one command, and reads what that printed when all of it is over.
#[test]
fn what_was_written_meanwhile_ends_the_wait() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.owner_says("And in blue.");
    let looked = r.client(&keeper, &["look", "claude-1"], "").stdout;
    assert!(!String::from_utf8(looked).unwrap().contains("in blue"));
    let both = "./ask say 'Faster or smaller?' && ./ask wait owner";
    let mut asking = Command::new("/bin/sh");
    asking.args(["-c", both]).current_dir(r.folder(&keeper));
    let asking = asking.stdout(Stdio::piped()).spawn().unwrap();
    let asking = std::thread::spawn(move || asking.wait_with_output().unwrap());
    r.until("it hears the owner", |_| asking.is_finished());
    let said = String::from_utf8(asking.join().unwrap().stdout).unwrap();
    assert_eq!(said, "said\nThe owner wrote: \"And in blue.\"\n");
    // Before the start there is no worker to give a picture to.
    write(&r.home, "images/1.png", "x");
    let said = r.answers(&keeper, "Like [image 1].");
    assert!(said.ends_with("Open it to see it.\n"), "{said}");
}

/// Nobody answers in the place of the keeper that was picked, also when one is there and waits.
#[test]
fn a_keeper_that_waits_makes_room_for_the_one_that_was_picked() {
    let mut r = Rig::talked(&["claude-1", "codex-1"]);
    r.tick();
    let pick = |r: &Rig, who: &str| {
        let (who, at) = (Some(who.to_string()), r.clock.now());
        *r.tools.choice.lock().unwrap() = Some(KeeperChoice { who, at });
    };
    let next = |r: &mut Rig, text: &str| {
        r.tick();
        assert_eq!(r.keeper(), None);
        r.pass(1);
        assert_eq!(r.keeper(), None, "nobody has written");
        r.owner_says(text);
        r.tick();
        let keeper = r.keeper().unwrap();
        assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
        keeper
    };
    let first = r.keeper().unwrap();
    let other = match first.account.as_str() {
        "claude-1" => "codex-1",
        _ => "claude-1",
    };
    pick(&r, other);
    r.pass(1);
    assert!(r.keeper().is_some(), "it is still thinking");
    r.sends(&first, &["wait", "owner"]);
    let second = next(&mut r, "And who are you?");
    assert_eq!(second.account, other);

    // The keeper names another one itself.
    r.sends(&second, &["wait", "owner"]);
    r.pass(1);
    assert_eq!(r.keeper().unwrap().id, second.id);
    r.answers(&second, "Let the other one do it.");
    r.asks(&second, &["keeper", &first.account]);
    r.sends(&second, &["wait", "owner"]);
    let third = next(&mut r, "Hello?");
    assert_eq!(third.account, first.account);

    // Its account is turned off, and what runs there may end by itself.
    *r.tools.choice.lock().unwrap() = None;
    let off = |a: &mut Account| a.selected = false;
    r.tools.change(&third.account, &mut { off }).unwrap();
    r.sends(&third, &["wait", "owner"]);
    r.tick();
    assert_eq!(r.keeper(), None);
}

/// Whatever ends a keeper that waits, the next one starts when the owner writes and not before.
#[test]
fn nobody_answers_twice_when_the_wait_is_cut_off() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.answers(&keeper, "Faster.");
    r.asks(&keeper, &["say", "How fast?"]);
    r.sends(&keeper, &["wait", "owner"]);
    for _ in 0..2 {
        r.start();
        r.pass(2);
        assert_eq!(r.keeper(), None);
        assert!(!r.sup().keeps_awake());
    }
    r.owner_says("Twice.");
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
    r.sends(&keeper, &["wait", "owner"]);
    r.stop();
    r.sup = None;
    let on = send_owner_command(&r.home, OwnerCommand::Resume, StdDuration::ZERO);
    assert!(on.unwrap().ok);
    r.start();
    r.pass(1);
    assert_eq!(r.keeper(), None);

    // What came while no engine ran is new.
    r.owner_says("Three times.");
    r.tick();
    let keeper = r.keeper().unwrap();
    r.sends(&keeper, &["wait", "owner"]);
    r.sup = None;
    let say = OwnerDecision::Say {
        text: "Four times.".to_string(),
        instead_of: None,
    };
    let say = OwnerCommand::Decide { decision: say };
    assert!(
        send_owner_command(&r.home, say, StdDuration::ZERO)
            .unwrap()
            .ok
    );
    r.start();
    r.tick();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("the owner wrote"));
}

/// The tool of the keeper has a limit of its own for a command. Then the keeper goes on, and it is not
/// the turn of the owner.
#[test]
fn a_wait_that_was_broken_off_is_none() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let mut asking = Command::new(r.folder(&keeper).join("ask"));
    let mut asking = asking.args(["wait", "owner"]).spawn().unwrap();
    let sign = r.home.join("owners-turn");
    r.until("the keeper waits", |_| sign.exists());
    assert!(!r.sup().keeps_awake());
    asking.kill().unwrap();
    asking.wait().unwrap();
    r.tick();
    assert!(!sign.exists() && r.sup().keeps_awake());
    assert_eq!(r.answers(&keeper, "Red."), "The owner wrote: \"Red.\"\n");
}

#[test]
fn what_nobody_has_read_starts_the_next_keeper() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.owner_says("Faster.");
    r.asks(&keeper, &["wait", "owner"]);
    r.end(&keeper, "");
    r.tick();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("the owner wrote"));
}

#[test]
fn the_owner_starts_the_goal_that_they_saw() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let talked = r.keeper().unwrap();
    r.asks(&talked, &["say", "Faster?"]);
    write(&r.work, "keeper/notes.md", "it is slow in one place");
    write(&r.work, "keeper/goal.md", "# Later than what they saw");
    r.sends(&talked, &["wait", "owner"]);
    // The project has changed since the talk began.
    write(&r.project, "n", "5\n");
    assert!(r.starts_it(" ", None).is_err());
    r.starts_it("# Twice as fast", Some("Yes, and small."))
        .unwrap();
    assert!(r.starts_it("# Again", None).is_err());
    r.tick();

    let keeper = r.keeper().unwrap();
    assert_ne!(keeper.id, talked.id);
    assert_eq!(r.sessions()[0].end, Some(SessionEnd::Stopped));
    assert_eq!(
        keeper.why.as_deref(),
        Some("the owner has started the goal")
    );
    let prompt = r.prompt(&keeper);
    let talk = "The goal: # Twice as fast\n\nowner: Make it better.\nyou: Faster?\n\
        owner: Yes, and small.\n(Here the owner started the work. What counts is the goal at the top,";
    assert!(prompt.contains(talk), "{prompt}");
    assert!(prompt.contains("./ask task"));
    assert_eq!(load_charter(r.l(), GOAL).unwrap().1, "# Twice as fast");
    let own = r.work.join("keeper");
    let read = |file: &str| fs::read_to_string(own.join(file)).unwrap();
    assert_eq!(read("project/n"), "5\n");
    assert_eq!(read("notes.md"), "it is slow in one place");
    let refused = r.is_refused(&keeper, &["wait", "owner"]);
    assert!(refused.contains("the work has begun"), "{refused}");
    r.asks(&keeper, &["task", "Write it."]);
    r.tick();
    assert!(r.worker("t1").is_some());

    // Nobody goes back to before the start, and the goal can be put in other words.
    let gone = r.owner_goes_back("n1", "Make it red.");
    assert_eq!(gone.unwrap_err(), "That is no longer part of the talk.");
    r.end_keeper();
    r.owner_says("Is it done?");
    r.owner_goes_back(GOAL, "Three times as fast.").unwrap();
    r.tick();
    let prompt = r.prompt(&r.keeper().unwrap());
    let talk = "The goal: Three times as fast.\n\nowner: Make it better.\n";
    assert!(prompt.contains(talk), "{prompt}");
    assert!(prompt.contains("owner: Yes, and small.") && !prompt.contains("Is it done?"));
    assert_eq!(read("notes.md"), "it is slow in one place");
}

/// Whatever is in the way, the start is on record or the owner hears that it is not.
#[test]
fn no_start_is_lost() {
    // The keeper was stopped, and the goal too.
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let now = r.clock.now();
    r.sup().interrupt_keeper(now).unwrap();
    r.tick();
    assert_eq!(r.keeper(), None);
    r.stop();
    let home = r.home.clone();
    let start = OwnerCommand::Decide {
        decision: OwnerDecision::Start {
            goal: "Make it better.".to_string(),
            text: None,
        },
    };
    let sent = std::thread::spawn({
        let start = start.clone();
        move || send_owner_command(&home, start, StdDuration::from_secs(30)).unwrap()
    });
    r.until("it is started", |_| sent.is_finished());
    assert!(sent.join().unwrap().ok);
    assert!(!r.home.join("STOP").exists());
    r.tick();
    let why = r.keeper().unwrap().why.unwrap();
    assert_eq!(why, "the owner has started the goal");

    // Nobody can be the keeper, and no engine runs: the next one begins with it.
    let mut r2 = Rig::draft_beside(r, "other", "claude-1");
    r2.sup = None;
    assert!(
        send_owner_command(&r2.home, start.clone(), StdDuration::ZERO)
            .unwrap()
            .ok
    );
    r2.start();
    r2.tick();
    assert_eq!(r2.keeper(), None);
    r2.pass(61);
    assert!(r2.keeper().is_some());

    // The project is gone: then nothing has begun, and the next try can work.
    let mut r3 = Rig::draft_beside(r2, "third", "none");
    let away = r3.project.with_file_name("away");
    fs::rename(&r3.project, &away).unwrap();
    let why = r3.starts_it("Make it better.", Some("Now.")).unwrap_err();
    assert!(why.contains("The work has not begun."), "{why}");
    assert!(is_draft(r3.l()).unwrap() && messages(r3.l()).unwrap().len() == 1);
    fs::rename(&away, &r3.project).unwrap();
    r3.starts_it("Make it better.", Some("Now.")).unwrap();
}

/// The goal goes back with the notes, also when one session has heard all of it.
#[test]
fn a_talk_can_go_back_to_each_answer() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    for (goal, answer) in [("red", "Red."), ("large", "Large."), ("cheap", "Cheap.")] {
        r.answers(&keeper, answer);
        write(&r.work, "keeper/goal.md", goal);
    }
    r.owner_goes_back("n3", "Small.").unwrap();
    r.tick();
    assert_eq!(r.goal_file().as_deref(), Some("red"));
    let next = r.keeper().unwrap();
    assert_ne!(next.id, keeper.id);
    let prompt = r.prompt(&next);
    let talk = "owner: Make it better.\nowner: Red.\nowner: Small.\n";
    assert!(
        prompt.contains(talk) && !prompt.contains("Large."),
        "{prompt}"
    );
    // What the keeper has not heard yet has changed nothing.
    write(&r.work, "keeper/goal.md", "red and small");
    r.owner_says("Larg.");
    r.tick();
    r.owner_goes_back("n6", "Large.").unwrap();
    r.tick();
    assert_eq!(r.goal_file().as_deref(), Some("red and small"));
    // Nor has what came after the last one was told to end.
    let last = r.keeper().unwrap();
    write(&r.work, "keeper/goal.md", "red and large");
    r.sends(&last, &["wait", "owner"]);
    r.pass(31);
    r.owner_says("Chep.");
    r.end(&last, "");
    r.tick();
    assert_ne!(r.keeper().unwrap().id, last.id);
    r.owner_goes_back("n8", "Cheap.").unwrap();
    r.tick();
    assert_eq!(r.goal_file().as_deref(), Some("red and large"));

    r.owner_goes_back("n1", "Make it worse.").unwrap();
    r.tick();
    assert_eq!(r.goal_file(), None);
    assert_eq!(talk_of(&r), ["Make it worse."]);
    assert!(r.owner_goes_back(GOAL, "x").is_err());
}

fn talk_of(r: &Rig) -> Vec<String> {
    let all = talk(r.l()).unwrap();
    assert_eq!(all.goal, all.messages[0].text);
    all.messages.into_iter().map(|m| m.text).collect()
}

/// A draft is one open goal like any other: it is found again, and it can be ended.
#[test]
fn a_draft_ends_when_the_owner_wants_something_new() {
    let mut r = Rig::talked(&["claude-1"]);
    r.tick();
    r.start();
    let find = |r: &Rig| hx_bench::goal::find_goal(&r.root(), &r.project).unwrap();
    assert_eq!(find(&r), Some(r.home.clone()));
    r.tick();
    let why = r.keeper().unwrap().why.unwrap();
    assert_eq!(why, "the owner wrote; your last session was cut off");
    r.owner(OwnerDecision::End).unwrap();
    r.tick();
    assert!(r.live().is_empty() && r.is_over());
    assert_eq!(find(&r), None);
    assert_eq!(load_charter(r.l(), GOAL).unwrap().0, CharterState::Ended);
}

// --- the talk after the start ----------------------------------------------------------------------

/// Why a task is over that was at work when the owner typed `/goal`.
const FOR_THE_GOAL: &str = "the owner stopped the work to change the goal";

impl Rig {
    /// `/goal`, with these words if there are any.
    fn opens_it_again(&mut self, text: Option<&str>) -> Result<String, String> {
        let text = text.map(str::to_string);
        self.owner(OwnerDecision::Goal { text })
    }

    /// The states of all tasks.
    fn states(&self) -> Vec<TaskState> {
        let all = tasks(self.l()).unwrap();
        all.into_iter().map(|t| t.state).collect()
    }

    fn lines_of_talk(&self) -> Vec<String> {
        let all = messages(self.l()).unwrap();
        all.into_iter().map(|m| m.text).collect()
    }
}

/// All agents stop and nothing is lost: the versions, the calls, the instruments and the notes.
#[test]
fn the_owner_changes_a_goal_during_the_work() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    r.close_account("codex-1", "", r.clock.now() + Duration::hours(9));
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    r.instrument(&keeper, "bench", &[("run", &once(&go, "cat n"))]);
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    write(&r.work, "keeper/notes.md", "bench is slow");
    write(&r.work, "keeper/goal.md", "of an older talk");
    r.asks(&keeper, &["task", "First."]);
    r.asks(
        &keeper,
        &["task", "Second.", "--from", "t0", "--model", "codex"],
    );
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/n", "5\n");
    r.runs(&worker, &["--version", ".", "bench"]);
    r.runs(&worker, &["bench", "late"]);
    write(&r.folder(&worker), "project/half", "half");
    assert_eq!(r.service_says("page", "hello"), "it is up");
    let page = group_in(&r.service_dir("page"));
    // In the middle of a request: nothing is done for them any more.
    let request = |line: &[&str]| {
        let words: Vec<String> = line.iter().map(|w| w.to_string()).collect();
        let id = format!("1-{}", std::process::id());
        let ask = parse(&words).unwrap();
        serde_json::to_string(&Request { id, ask }).unwrap()
    };
    let name = format!("outbox/1-{}.json", std::process::id());
    write(&r.folder(&worker), &name, &request(&["run", "bench"]));
    let task = request(&["task", "Third.", "--from", "t0"]);
    write(&r.folder(&keeper), &name, &task);

    r.opens_it_again(None).unwrap();
    // The window shows the goal at once, and no task is open.
    assert_eq!(r.goal_file().as_deref(), Some("Make it better."));
    assert_eq!(r.states(), [TaskState::Stopped; 2]);
    r.tick();
    assert_eq!(r.live(), []);
    assert!(!is_process_group_alive(pid_of(&r, &worker)));
    let ended = r.sessions();
    assert!(ended.iter().all(|s| s.end == Some(SessionEnd::Stopped)));
    assert_eq!(r.states(), [TaskState::Stopped; 2]);
    assert_eq!(r.task("t1").why.as_deref(), Some(FOR_THE_GOAL));
    assert_eq!(r.version("t1.2").from.as_deref(), Some("t0"));
    // A call that runs may have been given that folder.
    assert!(r.work.join("t1").exists());
    assert_eq!(calls(r.l()).unwrap().len(), 2);

    // It is the turn of the owner: nobody is asked, and what runs goes on.
    r.pass(5);
    assert_eq!(r.live(), []);
    assert!(r.call("c1").end.is_none() && r.sup().keeps_awake());
    assert_eq!(group_in(&r.service_dir("page")), page);
    let line = r.opens_it_again(None).unwrap_err();
    assert_eq!(line, "We are already working out the goal.");

    r.owner_says("It has to be small, not fast.");
    r.tick();
    let talks = r.keeper().unwrap();
    assert_eq!(talks.why.as_deref(), Some("the owner wrote"));
    let prompt = r.prompt(&talks);
    for part in [
        "was stopped to be changed",
        "Until then it was:\n  Make it better.\n  The calls up to c2 were made for that.)\nowner: It has",
        "These tasks were stopped: t1 (its work is t1.2), t2 (nothing was kept).",
        "What was measured up to c2 was for the goal of that time.",
        "tell the owner which results still count, and which instruments have to change",
        "./ask stop c7",
    ] {
        assert!(prompt.contains(part), "no {part} in {prompt}");
    }
    assert!(!prompt.contains("./ask task") && !prompt.contains("is not started yet"));
    let notes = fs::read_to_string(r.work.join("keeper/notes.md")).unwrap();
    assert_eq!(notes, "bench is slow");
    // It can look at what is there, and start nothing.
    assert!(r.work.join("keeper/project/half").metadata().is_err());
    assert!(r.asks(&talks, &["look", "t1"]).contains("version t1.2"));
    let lines: [&[&str]; 6] = [
        &["task", "Go on.", "--from", "t1.2"],
        &["run", "bench"],
        &["instrument", "bench", "It counts."],
        &["give", "t1", "Here."],
        &["stop", "t1", "wrong"],
        &["status", "Half is done."],
    ];
    for line in lines {
        let why = r.is_refused(&talks, line);
        assert!(
            why.contains("until the owner types /start"),
            "{line:?}: {why}"
        );
    }
    assert_eq!(
        r.asks(&talks, &["stop", "c2", "not needed"]),
        "c2 is stopped"
    );
    r.sends(&talks, &["wait", "owner"]);
    fs::write(&go, "").unwrap();
    assert_eq!(r.ended("c1"), ("ended".to_string(), "5".to_string()));
    r.pass(1);
    assert_eq!(r.keeper().unwrap().id, talks.id, "nobody is started for it");
    assert!(!r.work.join("t1").exists());
    assert!(r.asks(&talks, &["look", "c1"]).contains(": ended\n"));

    // The versions stay as they are, and so does the first one.
    let t0 = r.version("t0");
    write(&r.project, "n", "9\n");
    r.starts_it("Make it small.", Some("That is it.")).unwrap();
    r.tick();
    assert_eq!(r.version("t0"), t0);
    let keeper = r.keeper().unwrap();
    let why = "the owner has started the goal again; c2 (bench) stopped: not needed; \
        c1 (bench, t1.1) ended: 5";
    assert_eq!(keeper.why.as_deref(), Some(why));
    let prompt = r.prompt(&keeper);
    for part in [
        "The goal: Make it small.\n",
        "Until then it was:\n  Make it better.\n",
        "owner: That is it.\n(Here the owner started the work. What counts",
        "t1 (its work is t1.2), t2 (nothing was kept). None of them goes on by itself",
        "look which results still count",
    ] {
        assert!(prompt.contains(part), "no {part} in {prompt}");
    }
    r.asks(&keeper, &["task", "Go on.", "--from", "t1.2"]);
    r.tick();
    let project = r.folder(&r.worker("t3").unwrap()).join("project");
    let read = |file: &str| fs::read_to_string(project.join(file)).unwrap();
    assert_eq!((read("n"), read("half")), ("5\n".into(), "half".into()));
    assert_eq!(group_in(&r.service_dir("page")), page);
    // Later the notes know it, and where the talk turned stays in sight.
    r.end(&keeper, "");
    r.owner_says("How is it?");
    r.tick();
    let next = r.keeper().unwrap();
    assert_eq!(next.why.as_deref(), Some("the owner wrote"));
    let prompt = r.prompt(&next);
    assert!(!prompt.contains("These tasks were stopped"), "{prompt}");
    assert!(prompt.contains("The calls up to c2 were made for that."));
}

/// With the same goal the work goes on, however often and however fast the owner turns around. No
/// worker resumes by itself.
#[test]
fn an_unchanged_goal_goes_on() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."]]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half", "half");
    for _ in 0..3 {
        // Both before the engine has made a pass.
        r.opens_it_again(None).unwrap();
        r.starts_it("Make it better.\n", None).unwrap();
    }
    r.tick();
    assert_eq!(r.worker("t1"), None);
    assert_eq!(r.states(), [TaskState::Stopped]);
    assert_eq!(r.version("t1.1").task, "t1");
    let keeper = r.keeper().unwrap();
    assert_eq!(
        keeper.why.as_deref(),
        Some("the owner has started the goal again")
    );
    let prompt = r.prompt(&keeper);
    assert!(prompt.contains("has left it as it was"), "{prompt}");
    assert!(prompt.contains("These tasks were stopped: t1 (its work is t1.1)."));
    assert_eq!(
        prompt.matches("(Here the owner stopped the work").count(),
        3
    );
    assert_eq!(
        prompt.matches("(Here the owner started the work").count(),
        3
    );
    r.pass(3);
    assert_eq!(r.live(), [keeper]);

    // Another goal, and the same once more before a keeper has dealt with it: it is still another.
    for _ in 0..2 {
        r.opens_it_again(None).unwrap();
        r.starts_it("Make it red.", None).unwrap();
        r.tick();
    }
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(
        prompt.contains("the goal at the top takes its place"),
        "{prompt}"
    );
    assert!(prompt.contains("These tasks were stopped: t1 (its work is t1.1)."));
}

/// What came at the end of the work and what came during the talk is told after it, and starts nobody
/// before.
#[test]
fn nothing_that_came_before_the_start_is_lost_on_the_keeper() {
    let mut h = Records::new();
    h.keeper("w1", "ended", json!({"wake_at": "2026-01-01T00:00:00Z"}));
    h.task("t1", "ended");
    h.call("c1", json!({"end": "ended", "line": "4"}));
    let before = h.why().unwrap();
    assert!(before.contains("t1 ended; c1 (bench) ended: 4"), "{before}");
    h.call("c2", json!({}));
    reopen_charter(&mut h.l, GOAL, "Do it.").unwrap();
    assert_eq!(h.why(), None);
    h.call("c2", json!({"end": "ended", "line": "5"}));
    h.wake("k1", None, "a place is free");
    assert_eq!(h.why(), None, "nobody has written");
    h.owner("n1", "Is it enough?");
    assert_eq!(h.why().as_deref(), Some("the owner wrote"));
    // One that talks has read all of it: the one that works has to know it too.
    h.keeper(
        "w2",
        "ended",
        json!({"seen": ["n1", "c1", "c2", "t1", "k1"]}),
    );
    assert_eq!(h.why(), None);
    start_charter(&mut h.l, GOAL, Some("Do more.")).unwrap();
    let all = "the owner has started the goal again; t1 ended; queue says: a place is free; \
        c1 (bench) ended: 4; c2 (bench) ended: 5";
    assert_eq!(h.why().as_deref(), Some(all));
    // Also over a second talk, until one that works has dealt with it.
    h.keeper("w3", "limit", json!({}));
    assert_eq!(h.why(), Some(again(all)));
    reopen_charter(&mut h.l, GOAL, "Do more.").unwrap();
    assert_eq!(h.why(), None);
    start_charter(&mut h.l, GOAL, Some("Do less.")).unwrap();
    assert_eq!(h.why().as_deref(), Some(all));
    h.keeper("w4", "ended", json!({}));
    assert_eq!(h.why().as_deref(), Some(NOTHING));
}

/// Wherever hx breaks off, the goal is open again with all that belongs to that, or it goes on.
#[test]
fn a_crash_while_the_goal_is_opened_again_loses_nothing() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."], &["Second.", "--from", "t0"]]);
    r.tick();
    for task in ["t1", "t2"] {
        let worker = r.worker(task).unwrap();
        write(&r.folder(&worker), "project/half", task);
    }
    // Only that it is open is on record.
    reopen_charter(r.sup().ledger_mut(), GOAL, "Make it better.").unwrap();
    r.start();
    assert_eq!(r.states(), [TaskState::Stopped; 2]);
    r.pass(3);
    assert_eq!(r.live(), []);
    assert_eq!(r.states(), [TaskState::Stopped; 2]);
    for task in ["t1", "t2"] {
        assert_eq!(r.ends(task), [("claude-1".to_string(), SessionEnd::Lost)]);
        assert_eq!(r.version(&format!("{task}.1")).task, task);
        assert!(!r.work.join(task).exists());
    }
    // Over a restart it stays the turn of the owner, and the file of the goal as it is.
    write(&r.work, "keeper/goal.md", "Make it small.");
    r.start();
    r.pass(2);
    assert_eq!(r.live(), []);
    assert_eq!(r.goal_file().as_deref(), Some("Make it small."));
    r.starts_it("Make it small.", None).unwrap();
    r.tick();
    r.open(&[&["Third.", "--from", "t1.1"]]);

    // The same, and the start comes before the next engine.
    r.tick();
    assert!(r.worker("t3").is_some());
    reopen_charter(r.sup().ledger_mut(), GOAL, "Make it small.").unwrap();
    r.starts_it("Make it small.", None).unwrap();
    r.start();
    r.pass(2);
    assert_eq!(r.worker("t3"), None);
    assert_eq!(r.states(), [TaskState::Stopped; 3]);
    // The sign of a talk that was over says nothing of the keeper that worked.
    write(&r.home, "owners-turn", "");
    let keeper = r.keeper().unwrap();
    r.owner_says("Hello?");
    let last = messages(r.l()).unwrap().pop().unwrap().id;
    write(&r.home, "owners-turn", &last);
    r.start();
    let lost = r.sessions().into_iter().find(|s| s.id == keeper.id);
    assert_eq!(lost.unwrap().seen, [""; 0]);
}

/// Nobody goes back to before a `/goal` or a `/start`, and between them each talk goes back like the
/// first one.
#[test]
fn the_owner_goes_back_only_within_the_present_talk() {
    let gone = "That is no longer part of the talk.";
    let mut r = Rig::talked(&["claude-1"]);
    let notes = |r: &Rig| fs::read_to_string(r.work.join("keeper/notes.md")).unwrap();
    r.tick();
    r.starts_it("# Fast", None).unwrap();
    r.tick();
    write(&r.work, "keeper/notes.md", "it works");
    r.end_keeper();
    r.owner_says("In red.");
    r.tick();
    write(&r.work, "keeper/notes.md", "it works in red");
    // They take it back, and nobody has heard that before the goal is open again.
    r.owner_goes_back("n2", "In blue.").unwrap();
    r.opens_it_again(Some("I want something else.")).unwrap();
    r.tick();
    assert_eq!(notes(&r), "it works");
    assert_eq!(r.goal_file().as_deref(), Some("# Fast"));
    for of in ["n1", "n3", GOAL] {
        assert_eq!(r.owner_goes_back(of, "x").unwrap_err(), gone);
    }
    let talks = r.keeper().unwrap();
    assert_eq!(talks.why.as_deref(), Some("the owner wrote"));
    write(&r.work, "keeper/goal.md", "# Small");
    r.answers(&talks, "And cheap.");
    write(&r.work, "keeper/goal.md", "# Small and cheap");
    r.owner_goes_back("n5", "And light.").unwrap();
    r.tick();
    assert_eq!(r.goal_file().as_deref(), Some("# Small"));
    r.owner_goes_back("n4", "Something quite different.")
        .unwrap();
    r.tick();
    assert_eq!(r.goal_file().as_deref(), Some("# Fast"));
    let talk = ["Make it better.", "In blue.", "Something quite different."];
    assert_eq!(r.lines_of_talk(), talk);

    r.starts_it("# Different", None).unwrap();
    assert_eq!(r.owner_goes_back("n7", "x").unwrap_err(), gone);
    r.tick();
    let keeper = r.keeper().unwrap();
    let why = keeper.why.as_deref();
    assert_eq!(why, Some("the owner has started the goal again"));
    write(&r.work, "keeper/notes.md", "different");
    r.end_keeper();
    r.owner_says("Is it done?");
    r.owner_goes_back(GOAL, "# Quite different").unwrap();
    r.tick();
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(prompt.contains("The goal: # Quite different\n"), "{prompt}");
    assert!(prompt.contains("Until then it was:\n  # Fast)"));
    assert!(!prompt.contains("Is it done?") && !prompt.contains("In red."));
    assert_eq!(notes(&r), "it works");
    assert_eq!(r.lines_of_talk(), talk);
    // Opened once more, the goal is what it was last, in the words that took its place.
    r.opens_it_again(None).unwrap();
    assert_eq!(r.goal_file().as_deref(), Some("# Quite different"));
    assert_eq!(r.lines_of_talk(), talk);
    let now = hx_core::keeper::talk(r.l()).unwrap();
    assert_eq!(
        (now.goal.as_str(), now.goal_at),
        ("# Quite different", None)
    );
}

/// Whatever state the goal is in, the owner is heard.
#[test]
fn a_goal_is_opened_again_when_it_is_stopped_and_without_an_engine() {
    let goal = |text: Option<&str>| OwnerCommand::Decide {
        decision: OwnerDecision::Goal {
            text: text.map(str::to_string),
        },
    };
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."]]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half", "half");
    r.stop();
    assert_eq!(r.states(), [TaskState::Open]);
    r.sup = None;
    let sent = send_owner_command(&r.home, goal(Some("Smaller.")), StdDuration::ZERO);
    assert!(sent.unwrap().ok);
    assert!(!r.home.join("STOP").exists());
    r.start();
    r.tick();
    assert_eq!(r.states(), [TaskState::Stopped]);
    assert!(!r.work.join("t1").exists());
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("the owner wrote"));
    assert_eq!(r.live().len(), 1);
    // The owner stops the keeper of the talk, and starts all the same.
    let now = r.clock.now();
    r.sup().interrupt_keeper(now).unwrap();
    r.pass(1);
    assert_eq!(r.live(), []);
    r.starts_it("Make it smaller.", None).unwrap();
    r.tick();
    assert!(r.keeper().is_some());

    // A keeper that they had stopped during the work does not start for a `/goal` alone.
    let now = r.clock.now();
    r.sup().interrupt_keeper(now).unwrap();
    r.owner_says("Wait.");
    r.opens_it_again(Some("  ")).unwrap();
    r.pass(2);
    assert_eq!(r.live(), []);
    r.owner(OwnerDecision::End).unwrap();
    r.tick();
    assert!(r.is_over());
    assert_eq!(r.opens_it_again(None).unwrap_err(), "This goal is over.");
}

/// A task that waits for the limit of its account has work in its folder: it is kept too.
#[test]
fn a_task_that_waits_for_an_account_is_kept_when_the_goal_is_opened_again() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    r.open(&[&["First.", "--model", "claude"]]);
    let worker = r.worker("t1").unwrap();
    let until = r.clock.now() + Duration::hours(3);
    r.end_as(&worker, limit(until));
    assert_eq!(r.task("t1").state, TaskState::Open);
    write(&r.folder(&worker), "project/late", "late");
    r.opens_it_again(None).unwrap();
    r.pass(200);
    assert_eq!(r.live(), []);
    assert_eq!(r.states(), [TaskState::Stopped]);
    assert_eq!(r.version("t1.1").task, "t1");
    assert!(!r.work.join("t1").exists());
}

/// Slow and scarce as it may be, a call that measures the folder of a worker finds it there to its end.
#[test]
fn a_call_in_the_folder_of_a_stopped_worker_runs_to_its_end() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    r.instrument(&keeper, "bench", &[("run", &once(&go, "cat \"$1/n\""))]);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/n", "5\n");
    let folder = r.folder(&worker).join("project").display().to_string();
    r.runs(&worker, &["bench", &folder]);
    r.sends(&worker, &["wait", "c1"]);
    r.opens_it_again(None).unwrap();
    r.pass(2);
    assert_eq!(r.version("t1.1").task, "t1");
    // Also over the next start.
    r.starts_it("Make it small.", None).unwrap();
    r.pass(2);
    fs::write(&go, "").unwrap();
    assert_eq!(r.ended("c1"), ("ended".to_string(), "5".to_string()));
    r.tick();
    assert!(!r.work.join("t1").exists());
}

/// The owner may only have changed their mind: what no version has is still there, and the keeper is
/// told where.
#[test]
fn what_git_ignores_stays_when_the_goal_is_opened_again() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."], &["Second.", "--from", "t0"]]);
    r.tick();
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half", "half");
    r.stop();
    // It came after the version was kept, so nothing on record names it.
    write(&r.folder(&worker), "project/cache/results", "41");
    r.opens_it_again(None).unwrap();
    r.starts_it("Make it better.", None).unwrap();
    r.start();
    r.goes_on();
    let folder = r.work.join("t1/project");
    let results = folder.join("cache/results");
    assert_eq!(fs::read_to_string(&results).unwrap(), "41");
    assert!(!r.work.join("t2").exists());
    let prompt = r.prompt(&r.keeper().unwrap());
    let where_it_is = format!(
        "t1 (its work is t1.1; what git ignores is still in `{}`), t2 (its work is t2.1).",
        folder.display()
    );
    assert!(prompt.contains(&where_it_is), "{prompt}");
    r.pass(3);
    assert!(results.exists());
    // It goes with the goal.
    r.owner(OwnerDecision::End).unwrap();
    r.tick();
    assert!(!r.work.join("t1").exists());
}

/// What is left of a folder that was being removed is not the work of its task.
#[test]
fn a_crash_while_a_folder_is_removed_makes_no_version_of_the_rest() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."]]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/a", "a");
    r.opens_it_again(None).unwrap();
    r.tick();
    assert!(!r.work.join("t1").exists());
    // As a removal that broke off leaves it.
    write(&r.work, "t1.gone/project/a", "a");
    r.start();
    r.tick();
    assert!(!r.work.join("t1.gone").exists());
    let all = versions(r.l()).unwrap();
    let all: Vec<_> = all.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(all, ["t0", "t1.1"]);
}

/// A result is named with the goal that it was made for, and with no other.
#[test]
fn calls_are_named_with_the_goal_they_were_made_for() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", NUMBER)]);
    r.runs(&keeper, &["--version", "t0", "bench"]);
    r.ended("c1");
    r.end_keeper();
    let turns = |r: &mut Rig, goal: &str| {
        r.opens_it_again(None).unwrap();
        r.starts_it(goal, None).unwrap();
        r.tick();
        let keeper = r.keeper().unwrap();
        let prompt = r.prompt(&keeper);
        (keeper, prompt)
    };
    let was = |goal: &str, calls: &str| {
        let made = format!("\n  The calls {calls} were made for that.");
        let made = if calls.is_empty() { "" } else { &made };
        format!("Until then it was:\n  {goal}{made})\n")
    };
    let (_, prompt) = turns(&mut r, "Make it red.");
    assert!(prompt.contains("What was measured up to c1 was for the goal of that time."));
    // Nothing was called for that one, and the goal is what it was when c1 was made.
    let (_, prompt) = turns(&mut r, "Make it better.");
    assert!(prompt.contains(&was("Make it better.", "up to c1")));
    assert!(prompt.contains(&was("Make it red.", "")), "{prompt}");
    assert!(!prompt.contains("What was measured"), "{prompt}");
    assert!(!prompt.contains("has left it as it was"), "{prompt}");
    // A third goal, before any keeper has dealt with that: c1 counts again as one for another.
    let (keeper, prompt) = turns(&mut r, "Make it small.");
    assert!(
        prompt.contains("What was measured up to c1 was"),
        "{prompt}"
    );
    for _ in 0..2 {
        r.runs(&keeper, &["--version", "t0", "bench"]);
    }
    r.ended("c2");
    r.ended("c3");
    let (_, prompt) = turns(&mut r, "Make it better.");
    assert!(prompt.contains(&was("Make it small.", "from c2 to c3")));
    assert!(
        prompt.contains("What was measured from c2 to c3 was for the goal of that time."),
        "{prompt}"
    );
}

/// The stopped tasks are told until a keeper has dealt with them whose notes are still there: neither
/// longer, nor shorter.
#[test]
fn stopped_tasks_are_told_as_long_as_the_notes_do_not_know_of_them() {
    let told = "These tasks were stopped: t1 (its work is t1.1).";
    let mut r = Rig::new(&["claude-1"]);
    let notes = |r: &Rig| fs::read_to_string(r.work.join("keeper/notes.md")).unwrap();
    r.open(&[&["First."]]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half", "half");
    r.opens_it_again(None).unwrap();
    r.starts_it("# Small", None).unwrap();
    r.tick();
    write(&r.work, "keeper/notes.md", "t1 is to go on");
    r.end_keeper();
    // The notes that knew of it are gone.
    r.owner_goes_back(GOAL, "# Smaller").unwrap();
    r.tick();
    assert_eq!(notes(&r), "");
    r.opens_it_again(None).unwrap();
    r.starts_it("# Smaller", None).unwrap();
    r.tick();
    let keeper = r.keeper().unwrap();
    assert!(r.prompt(&keeper).contains(told), "{}", r.prompt(&keeper));

    write(&r.work, "keeper/notes.md", "t1 is done");
    r.end_keeper();
    r.owner_says("How is it?");
    r.tick();
    assert!(!r.prompt(&r.keeper().unwrap()).contains(told));
    r.end_keeper();
    // Only the last message is taken back, and the notes from before it know all.
    let last = messages(r.l()).unwrap().pop().unwrap().id;
    r.owner_goes_back(&last, "How fast is it?").unwrap();
    r.tick();
    assert_eq!(notes(&r), "t1 is done");
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(prompt.contains("owner: How fast is it?"));
    assert!(!prompt.contains(told), "{prompt}");
}

/// Where another goal stood is not where this one stands.
#[test]
fn the_status_goes_with_its_goal() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["status", "41 of 44 checks pass."]);
    r.opens_it_again(None).unwrap();
    r.starts_it("Make it better.\n", None).unwrap();
    r.tick();
    let said = |r: &Rig| status(r.l()).unwrap().map(|s| s.text);
    assert_eq!(said(&r).as_deref(), Some("41 of 44 checks pass."));
    // Other words for it by going back are no new start.
    r.owner_goes_back(GOAL, "Make it much better.").unwrap();
    assert!(said(&r).is_some());
    r.opens_it_again(None).unwrap();
    r.starts_it("Make it red.", None).unwrap();
    r.tick();
    assert_eq!(said(&r), None);
    let keeper = r.keeper().unwrap();
    assert!(!r.prompt(&keeper).contains("41 of 44"));
    r.asks(&keeper, &["status", "It is half red."]);
    assert_eq!(said(&r).as_deref(), Some("It is half red."));
}

// --- what wakes the keeper, from the ledger alone --------------------------------------------------

struct Records {
    _dir: TempDir,
    l: Ledger,
}

impl Records {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let mut l = Ledger::open(dir.path()).unwrap();
        record_charter(&mut l, GOAL, "Do it.").unwrap();
        start_charter(&mut l, GOAL, None).unwrap();
        Self { _dir: dir, l }
    }

    fn add(&mut self, event: &str, by: &str, data: Value) {
        self.l.append(event, by, data).unwrap();
        // The next record has a later time.
        std::thread::sleep(StdDuration::from_millis(2));
    }

    fn keeper(&mut self, id: &str, end: &str, more: Value) {
        let mut session = json!({"id": id, "role": "keeper", "account": "claude-1",
            "tool_version": "1", "state": "started"});
        for (k, v) in more.as_object().unwrap() {
            session[k] = v.clone();
        }
        self.add("session.changed", "runner", session.clone());
        session["state"] = json!("ended");
        session["end"] = json!(end);
        self.add("session.changed", "runner", session);
    }

    fn task(&mut self, id: &str, state: &str) {
        let task = json!({"id": id, "state": state, "text": "Write it.", "from": "t0"});
        self.add("task.changed", "runner", task);
    }

    /// A call of `bench`, with what is not as usual.
    fn call(&mut self, id: &str, more: Value) {
        let mut call = json!({"id": id, "instrument": "bench", "set": "o1", "args": ""});
        call.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        self.add("call.changed", "runner", call);
    }

    fn wake(&mut self, id: &str, call: Option<&str>, text: &str) {
        let wake = json!({"id": id, "instrument": "queue", "call": call, "text": text});
        self.add("keeper.woken", "runner", wake);
    }

    fn owner(&mut self, id: &str, text: &str) {
        let said = json!({"id": id, "who": "owner", "text": text});
        self.add("message.said", "owner", said);
    }

    fn why(&self) -> Option<String> {
        wake_reason(&self.l, &[], &[], Utc::now()).unwrap()
    }
}

const NOTHING: &str = "no task or call is open and nothing is planned";

/// The same reason for the keeper that comes after one that was cut off.
fn again(why: &str) -> String {
    format!("{why}; your last session was cut off")
}

#[test]
fn a_keeper_that_never_ended_by_itself_is_woken_for_the_goal() {
    let mut r = Records::new();
    let first = r.why();
    r.keeper("w1", "limit", json!({}));
    assert_eq!(r.why().unwrap(), again(first.as_deref().unwrap()));
    r.keeper("w2", "ended", json!({}));
    assert_ne!(r.why(), first);
}

#[test]
fn each_reason_wakes_the_keeper_until_a_session_has_ended_with_it() {
    let after = |f: &dyn Fn(&mut Records)| {
        let mut r = Records::new();
        r.keeper("w1", "ended", json!({}));
        f(&mut r);
        let why = r.why();
        // A session that is cut off has not dealt with it.
        r.keeper("w2", "limit", json!({}));
        assert_eq!(r.why(), why.as_deref().map(again));
        r.keeper("w3", "ended", json!({"why": why}));
        assert!(r.why().is_none_or(|next| next == NOTHING));
        why.unwrap()
    };
    assert_eq!(after(&|r| r.task("t1", "ended")), "t1 ended");
    assert_eq!(after(&|r| r.owner("n1", "Go.")), "the owner wrote");
    let called = |more: Value| after(&move |r| r.call("c7", more.clone()));
    assert_eq!(
        called(json!({"version": "t3.2", "task": "t3", "end": "ended", "line": "41 of 44 pass"})),
        "c7 (bench, t3.2) ended: 41 of 44 pass"
    );
    assert_eq!(
        called(json!({"end": "failed, exit code 3", "line": "no such file"})),
        "c7 (bench) failed, exit code 3: no such file"
    );
    assert_eq!(
        called(json!({"end": "cut off: hx was stopped"})),
        "c7 (bench) was cut off: hx was stopped"
    );
    assert_eq!(
        after(&|r| r.wake("k1", None, "a place is free")),
        "queue says: a place is free"
    );
}

#[test]
fn what_a_whole_session_has_read_is_no_news_for_the_next_one() {
    let mut r = Records::new();
    let mut session = json!({"id": "w1", "role": "keeper", "account": "claude-1",
        "tool_version": "1", "state": "started"});
    r.owner("n1", "Use blue.");
    r.add("session.changed", "runner", session.clone());
    for n in 1..=2 {
        r.task(&format!("t{n}"), "ended");
        r.call(&format!("c{n}"), json!({"end": "ended", "line": "ok"}));
        r.wake(&format!("k{n}"), Some(&format!("c{n}")), "half");
    }
    session["state"] = json!("ended");
    session["end"] = json!("ended");
    session["seen"] = json!(["t1", "c1", "k1"]);
    r.add("session.changed", "runner", session);
    let new = "t2 ended; c2 (queue) says: half; c2 (bench) ended: ok";
    assert_eq!(r.why().unwrap(), new);
    // Its notes are gone with the talk, and what they said of it too.
    let back = json!({"id": "n2", "who": "owner", "text": "Use red.", "instead_of": "n1"});
    r.add("message.said", "owner", back);
    let why = r.why().unwrap();
    assert!(why.contains("; t1 ended; t2 ended; "), "{why}");
    assert!(why.contains("; c1 (bench) ended: ok; "), "{why}");
}

#[test]
fn many_calls_and_many_wakes_are_told_in_a_few_words() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    for n in 1..=13 {
        r.wake(&format!("k{n}"), None, &format!("{n} wait"));
    }
    r.wake("k14", Some("c1"), "half");
    // The first one that began ends last.
    r.call("c1", json!({}));
    for n in (2..=50).chain([1]) {
        r.call(&format!("c{n}"), json!({"end": "ended", "line": "ok"}));
    }
    let last = (42..=50).chain([1]);
    let last: Vec<String> = last.map(|n| format!("c{n} (bench) ended: ok")).collect();
    assert_eq!(
        r.why().unwrap(),
        format!(
            "queue says: 13 wait (and 12 before); c1 (queue) says: half; {}; and 40 more calls",
            last.join("; ")
        )
    );
}

#[test]
fn the_other_reasons() {
    let mut r = Records::new();
    let soon = Utc::now() + Duration::minutes(10);
    r.keeper("w1", "ended", json!({"wake_at": soon}));
    // It waits for the time, and for nothing else.
    assert_eq!(r.why(), None);
    let then = wake_reason(&r.l, &[], &[], soon).unwrap();
    assert_eq!(then.unwrap(), "the time you asked for has come");

    let quiet = "t1 has said nothing for a long time".to_string();
    let why = wake_reason(&r.l, &[], std::slice::from_ref(&quiet), Utc::now()).unwrap();
    assert_eq!(why, Some(quiet));

    r.wake("k1", None, "Look here.");
    r.owner("n1", "Go.");
    r.add(
        "message.said",
        "runner",
        json!({"id": "n2", "who": "keeper", "text": "Yes."}),
    );
    let both = r.why().unwrap();
    assert!(
        both.starts_with("the owner wrote; ") && !both.contains('\n'),
        "{both}"
    );
}

#[test]
fn a_worker_that_is_at_work_reads_how_its_own_calls_ended() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    r.task("t1", "running");
    r.call("c1", json!({"task": "t1"}));
    r.call("c1", json!({"task": "t1", "end": "ended", "line": "5"}));
    assert_eq!(r.why(), None);
    // What it says with `wake` is for the keeper, at once.
    r.wake("k1", Some("c1"), "half");
    assert_eq!(r.why().unwrap(), "c1 (queue) says: half");
    r.task("t1", "ended");
    let why = "t1 ended; c1 (queue) says: half; c1 (bench) ended: 5";
    assert_eq!(r.why().unwrap(), why);
}

/// What the worker could read itself takes no place from what only the keeper hears.
#[test]
fn many_calls_of_a_worker_hide_no_call_of_the_keeper() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    r.task("t1", "running");
    r.call("c1", json!({"end": "failed, exit code 3"}));
    for n in 2..=13 {
        let more = json!({"task": "t1", "end": "ended", "line": "ok"});
        r.call(&format!("c{n}"), more);
    }
    r.call("c14", json!({"task": "t1"}));
    r.task("t1", "ended");
    r.call("c14", json!({"task": "t1", "end": "ended", "line": "late"}));
    let own: Vec<String> = (6..=13)
        .map(|n| format!("c{n} (bench) ended: ok"))
        .collect();
    let why = format!(
        "t1 ended; {}; c1 (bench) failed, exit code 3; c14 (bench) ended: late; and 4 more calls",
        own.join("; ")
    );
    assert_eq!(r.why().unwrap(), why);
}

#[test]
fn the_next_keeper_hears_how_the_last_one_failed() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    r.owner("n1", "Go.");
    let failed = json!({"account": "claude-2", "model": "big", "words": "no such\nmodel"});
    r.keeper("w2", "failed", failed);
    let why = "the owner wrote; your last session, as claude-2/big, failed: no such model";
    assert_eq!(r.why().unwrap(), why);
}

#[test]
fn what_the_keeper_stopped_does_not_wake_it() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    r.task("t1", "stopped");
    r.call("c1", json!({"end": "stopped: too slow"}));
    assert_eq!(r.why().unwrap(), NOTHING);
}

#[test]
fn a_keeper_that_gave_a_version_is_left_alone() {
    let mut r = Records::new();
    let mut session = json!({"id": "w1", "role": "keeper", "account": "claude-1",
        "tool_version": "1", "state": "started"});
    r.add("session.changed", "runner", session.clone());
    let given = json!({"id": "n1", "who": "keeper", "text": "Here.", "result": "t1.1"});
    r.add("message.said", "runner", given);
    session["state"] = json!("ended");
    session["end"] = json!("ended");
    r.add("session.changed", "runner", session);
    assert_eq!(r.why(), None);
}

#[test]
fn with_nothing_planned_it_is_woken_once_more_and_not_again() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    assert_eq!(r.why().unwrap(), NOTHING);
    // What it says to the owner is not a plan.
    r.keeper("w2", "ended", json!({"why": NOTHING}));
    r.add(
        "message.said",
        "runner",
        json!({"id": "n1", "who": "keeper", "text": "I wait."}),
    );
    assert_eq!(r.why(), None);

    // Something came in between: then once more.
    r.task("t1", "ended");
    r.keeper("w3", "ended", json!({"why": "t1 ended"}));
    assert_eq!(r.why().unwrap(), NOTHING);

    // A look at what was over before is nothing new.
    r.keeper("w4", "ended", json!({"why": NOTHING, "seen": ["t1"]}));
    assert_eq!(r.why(), None);
}

/// It is not woken for an end that it has read, and still the goal does not stand still after it.
#[test]
fn a_keeper_that_went_on_with_nothing_planned_is_woken_again() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[]);
    r.tick();
    for _ in 0..2 {
        let keeper = r.keeper().unwrap();
        assert_eq!(keeper.why.as_deref(), Some(NOTHING));
        r.instrument(&keeper, "bench", &[("run", "#!/bin/sh\necho 5\n")]);
        let id = r.runs(&keeper, &["bench"]);
        r.ended(&id);
        r.client(&keeper, &["look", &id], "");
        r.end(&keeper, "");
        r.tick();
    }
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some(NOTHING));
    r.client(&keeper, &["look", "c1"], "");
    r.end(&keeper, "");
    r.pass(3);
    assert!(r.keeper().is_none());
}

#[test]
fn while_something_is_under_way_nothing_is_missing() {
    let cases: [&dyn Fn(&mut Records); 3] = [
        &|r| r.task("t1", "open"),
        &|r| r.task("t1", "running"),
        &|r| r.call("c1", json!({})),
    ];
    for add in cases {
        let mut r = Records::new();
        r.keeper("w1", "ended", json!({}));
        add(&mut r);
        assert_eq!(r.why(), None);
    }
    // A service runs for ever, so it is no plan.
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    let set = json!({"id": "o1", "name": "page", "state": "in_use", "text": "For the owner."});
    r.add("instrument.set", "runner", set);
    assert_eq!(r.why().unwrap(), NOTHING);
}

// --- the loop --------------------------------------------------------------------------------------

#[test]
fn the_keeper_starts_with_the_goal_and_what_it_opens_is_worked_on() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.id, "w1");
    assert_eq!(keeper.tool_version, "1.2.3");
    let folder = r.folder(&keeper);
    for name in [
        "ask",
        "notes.md",
        "instruments",
        "project/n",
        "outbox",
        "inbox",
    ] {
        assert!(folder.join(name).exists(), "{name}");
    }
    let prompt = fs::read_to_string(r.home.join("sessions/w1/prompt.md")).unwrap();
    assert!(prompt.contains("The goal: Make it better.\n"), "{prompt}");
    // What it is told about the effort is what happens.
    for vendor in [ProviderKind::Claude, ProviderKind::Codex] {
        let effort = usual_effort(vendor).unwrap();
        let words = format!("Without EFFORT it is `{effort}` for claude and codex");
        assert!(prompt.contains(&words), "{prompt}");
    }
    write(&folder, "notes.md", "remember");
    write(&folder, "project/of-the-keeper", "gone at the next start");

    // The real program behind `./ask`, while hx makes its passes.
    let line = ["task", "Write it.\nAll of it.", "--from", "hx/t0"];
    let said = r.client(&keeper, &line, "");
    assert_eq!(said.stdout, b"t1 is open, from t0\n");
    assert_eq!(said.status.code(), Some(0));

    let worker = r.worker("t1").unwrap();
    assert_eq!(worker.id, "w2");
    assert_ne!(worker.account, keeper.account);
    assert_eq!(r.task("t1").state, TaskState::Running);
    let prompt = fs::read_to_string(r.home.join("sessions/w2/prompt.md")).unwrap();
    assert!(prompt.contains("Write it.\nAll of it."));
    assert!(!prompt.contains("cut off") && !prompt.contains("Make it better."));
    assert!(prompt.contains("Nobody can answer you while you work"));
    assert!(prompt.contains("wait in one command that looks by itself"));

    write(&r.folder(&worker), "project/new.txt", "work");
    r.end(&worker, "I wrote it.");
    let task = r.task("t1");
    assert_eq!(task.state, TaskState::Ended);
    assert_eq!(task.said.as_deref(), Some("I wrote it."));
    assert_eq!(r.version("t1.1").from.as_deref(), Some("t0"));
    // Its work is a version now, so the folder is not needed any more.
    assert!(!r.folder(&worker).exists());

    r.end_keeper();
    let next = r.keeper().unwrap();
    assert_eq!(next.why.as_deref(), Some("t1 ended"));
    assert_eq!(
        fs::read_to_string(folder.join("notes.md")).unwrap(),
        "remember"
    );
    assert!(!folder.join("project/of-the-keeper").exists());
}

#[test]
fn one_extra_wake_and_then_only_the_owner() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    r.end_keeper();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
    r.end_keeper();
    r.pass(5);
    assert_eq!(r.live(), []);
    r.owner_says("Go on.");
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
    let prompt = r.home.join("sessions").join(&keeper.id).join("prompt.md");
    assert!(fs::read_to_string(prompt)
        .unwrap()
        .contains("owner: Go on.\n"));
}

#[test]
fn a_message_is_said_again_when_the_session_that_had_it_is_cut_off() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.tick();
    r.end_keeper();
    r.end_keeper();
    r.owner_says("Go on.");
    r.tick();
    let keeper = r.keeper().unwrap();
    let until = r.clock.now() + Duration::hours(3);
    r.end_as(&keeper, limit(until));
    let next = r.keeper().unwrap();
    assert_ne!(next.account, keeper.account);
    assert_eq!(next.why.unwrap(), again("the owner wrote"));
}

#[test]
fn after_a_limit_the_task_goes_on_in_its_folder_with_another_account() {
    let mut r = Rig::new(&["claude-1", "codex-1", "claude-2", "codex-2"]);
    r.open(&[&["Write it."]]);
    let worker = r.worker("t1").unwrap();
    let project = r.folder(&worker).join("project");
    write(&project, "half.txt", "half");
    write(&project, "cache/big", "git ignores this");
    let until = r.clock.now() + Duration::hours(3);
    r.end_as(&worker, limit(until));

    let next = r.worker("t1").unwrap();
    assert_ne!(next.account, worker.account);
    assert_eq!(r.ends("t1"), [(worker.account.clone(), SessionEnd::Limit)]);
    let all = r.tools.accounts().unwrap();
    let closed = all.iter().find(|a| a.id == worker.account).unwrap();
    assert_eq!(closed.limits.closed[""].until, until);
    // The work is kept, and what git ignores is still there.
    assert_eq!(r.version("t1.1").left_out, ["cache/"]);
    assert!(project.join("cache/big").exists() && project.join("half.txt").exists());
    let is_told = |r: &Rig, next: &Session, before: &[&Session]| {
        let prompt = r.home.join("sessions").join(&next.id).join("prompt.md");
        let prompt = fs::read_to_string(prompt).unwrap();
        let records = before.iter().map(|s| r.record(s));
        let records: Vec<_> = records
            .inspect(|record| assert!(record.is_file()))
            .map(|record| record.display().to_string())
            .collect();
        let words = format!(
            "An earlier session on this task was cut off. Its work so far is in this folder. What \
             was done is recorded in {}.\n",
            records.join(", ")
        );
        assert!(prompt.contains(&words), "{prompt}");
    };
    is_told(&r, &next, &[&worker]);
    // The next one meets its limit at once. The one after it hears of both.
    r.end_as(&next, limit(until));
    let last = r.worker("t1").unwrap();
    is_told(&r, &last, &[&worker, &next]);
    // The same files are not a new version.
    r.end(&last, "Done.");
    assert_eq!(versions(r.l()).unwrap().len(), 2);
}

#[test]
fn a_task_for_a_model_without_an_account_waits_and_others_go_on() {
    let mut r = Rig::new(&["claude-1", "codex-1", "codex-2"]);
    let until = r.clock.now() + Duration::minutes(90);
    r.close_account("claude-1", "big", until);
    r.open(&[&["First.", "--model", "claude/big"], &["Second."]]);
    assert_eq!(r.task("t1").state, TaskState::Open);
    assert_eq!(r.task("t2").state, TaskState::Running);
    r.owner_says("How is it?");
    r.tick();
    let keeper = r.keeper().unwrap();
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains("open\n  t1  waits for claude/big until "),
        "{look}"
    );
    assert!(look.contains("running\n  t2  from t0, "), "{look}");
    r.end(&keeper, "");
    r.clock.advance_mins(91);
    r.tick();
    let worker = r.worker("t1").unwrap();
    assert_eq!(
        (worker.account.as_str(), worker.model.as_deref()),
        ("claude-1", Some("big"))
    );
}

/// Such a task waits for the owner, who may be asleep: the keeper can choose another account.
#[test]
fn the_keeper_hears_of_a_task_whose_account_is_out_of_use() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["First.", "--model", "claude-2"]]);
    let worker = r.worker("t1").unwrap();
    r.end_as(&worker, signed_out());
    assert_eq!(r.task("t1").state, TaskState::Open);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some(NOTHING));
    let look = r.asks(&keeper, &["look"]);
    let waits = "open\n  t1  waits for claude-2 (claude-2 is signed out): First.";
    assert!(look.contains(waits), "{look}");

    // It has heard: once is enough, until something else happens.
    r.end(&keeper, "");
    r.pass(30);
    assert_eq!(r.live(), []);

    // The owner signs in, and the task goes on.
    r.tools.accounts.lock().unwrap()[1].signed_in = true;
    r.tick();
    assert_eq!(r.worker("t1").unwrap().account, "claude-2");
}

#[test]
fn a_session_from_before_the_sign_in_does_not_sign_the_account_out_again() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."], &["Second.", "--from", "t0"]]);
    let [first, second] = ["t1", "t2"].map(|t| r.worker(t).unwrap());
    r.clock.advance_mins(1);
    r.end_as(&first, signed_out());
    assert!(!r.tools.accounts().unwrap()[0].signed_in);
    r.clock.advance_mins(1);
    {
        let account = &mut r.tools.accounts.lock().unwrap()[0];
        (account.signed_in, account.signed_in_at) = (true, Some(r.clock.now()));
    }
    r.end_as(&second, signed_out());
    assert!(r.tools.accounts().unwrap()[0].signed_in);
    // One that began with the new sign-in does.
    r.clock.advance_mins(1);
    r.pass(1);
    let again = r.worker("t2").or(r.worker("t1")).unwrap();
    r.end_as(&again, signed_out());
    assert!(!r.tools.accounts().unwrap()[0].signed_in);
}

/// A pass takes half a minute when a tool is slow, and the owner signs in meanwhile: after the time that
/// the pass goes by.
#[test]
fn a_session_from_before_the_sign_in_says_nothing_in_a_slow_pass_either() {
    for end in [signed_out(), broken()] {
        let mut r = Rig::new(&["claude-1"]);
        r.open(&[&["First."]]);
        let first = r.worker("t1").unwrap();
        let signed_in_at = r.clock.now() + TimeDelta::seconds(5);
        r.tools.accounts.lock().unwrap()[0].signed_in_at = Some(signed_in_at);
        r.end_as(&first, end);
        let account = &r.tools.accounts().unwrap()[0];
        assert!(account.signed_in && account.limits.closed.is_empty());
    }
}

/// The tool of a computer that slept, or was offline, said that it is signed out. Nobody answers in the
/// place of the chosen keeper, and it comes back without the owner.
#[test]
fn a_keeper_whose_sign_in_was_only_out_of_reach_comes_back() {
    let mut r = Rig::new(&["agy-1", "codex-1"]);
    *r.tools.choice.lock().unwrap() = Some(KeeperChoice {
        who: Some("agy/big".to_string()),
        at: r.clock.now(),
    });
    r.tick();
    r.end_as(&r.keeper().unwrap(), signed_out());
    r.owner_says("Who are you?");
    r.tick();
    assert_eq!(r.live(), []);
    // Its tool is asked after a rest, and again after another one.
    r.pass(11);
    assert!(!r.tools.accounts().unwrap()[0].signed_in);
    r.tools.back.lock().unwrap().push("agy-1".to_string());
    r.pass(5);
    assert_eq!(r.live(), []);
    r.pass(6);
    let back = r.keeper().unwrap();
    assert_eq!(
        (&*back.account, back.model.as_deref()),
        ("agy-1", Some("big"))
    );
    let why = back.why.unwrap();
    assert!(why.contains("the owner wrote"), "{why}");
}

#[test]
fn ten_tasks_on_one_account_all_run_at_once() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    for n in 1..=10 {
        let said = r.asks(&keeper, &["task", "Try one way.", "--from", "t0"]);
        assert_eq!(said, format!("t{n} is open, from t0"));
    }
    assert_eq!(r.live().len(), 11);
    // The keeper that comes when the owner writes waits for none of them.
    r.end(&keeper, "");
    r.owner_says("Stop, that is wrong.");
    r.tick();
    assert_eq!(r.live().len(), 11);
    assert!(r.live().iter().all(|s| s.account == "claude-1"));
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("the owner wrote"));
}

#[test]
fn a_pass_starts_one_worker_so_that_nobody_waits_long_for_an_answer() {
    let mut r = Rig::new(&["claude-1"]);
    r.close_account("claude-1", "big", r.clock.now() + Duration::minutes(5));
    let task = ["Try.", "--model", "claude/big"];
    r.open(&[&task, &task, &task]);
    assert_eq!(r.live(), []);
    r.clock.advance_mins(6);
    for running in 1..=3 {
        r.tick();
        assert_eq!(r.live().len(), running);
    }
}

#[test]
fn two_goals_share_an_account() {
    let mut one = Rig::new(&["claude-1"]);
    let mut two = one.beside("other");
    for r in [&mut one, &mut two] {
        r.open(&[&["First."]]);
    }
    let (a, b) = (one.worker("t1").unwrap(), two.worker("t1").unwrap());
    assert_eq!((&*a.account, &*b.account), ("claude-1", "claude-1"));

    // It is used up: the other goal's session goes on to its own end, which opens nothing.
    let until = one.clock.now() + Duration::hours(3);
    one.end_as(&a, limit(until));
    assert!(one.worker("t1").is_none());
    two.tick();
    assert!(two.worker("t1").is_some());
    two.end(&b, "Done.");
    assert_eq!(two.task("t1").state, TaskState::Ended);
    for r in [&mut one, &mut two] {
        r.tick();
        assert_eq!(r.live(), []);
    }
    one.clock.set(until + Duration::minutes(1));
    one.tick();
    two.tick();
    assert!(one.worker("t1").is_some() && two.keeper().is_some());
}

#[test]
fn the_keeper_says_who_it_is_and_nobody_else_serves_while_that_one_is_used_up() {
    let mut r = Rig::new(&["claude-1", "claude-2", "codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!((&*keeper.account, &keeper.model), ("claude-1", &None));
    let said = r.asks(&keeper, &["keeper", "claude-2/big"]);
    assert!(said.starts_with("you are claude-2/big from your next session on"));
    for (who, why) in [
        (
            "claude-9",
            "there is no account claude-9 that the owner selected",
        ),
        ("agy/x", "no account of agy is selected"),
    ] {
        assert_eq!(r.is_refused(&keeper, &["keeper", who]), why);
    }
    // It holds although the session that said it is cut off, and for every one that follows.
    let who = |r: &Rig| r.keeper().map(|k| (k.account, k.model)).unwrap();
    let big = || ("claude-2".to_string(), Some("big".to_string()));
    let soon = r.clock.now() + Duration::minutes(30);
    r.end_as(&keeper, limit(soon));
    assert_eq!(who(&r), big());
    r.owner_says("Hello.");
    r.end_keeper();
    assert_eq!(who(&r), big());

    // While it is used up, no other one takes its place.
    let until = r.clock.now() + Duration::hours(3);
    let keeper = r.keeper().unwrap();
    r.end_as(&keeper, limit(until));
    r.owner_says("And now?");
    r.tick();
    assert_eq!(r.live(), []);
    r.clock.set(until + Duration::minutes(1));
    r.tick();
    assert_eq!(who(&r), big());
}

/// The owner's choice counts from the next session on, until a later keeper names another one. It is
/// tried again after a failure: only the owner takes it back.
#[test]
fn the_owner_chooses_the_keeper() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    let choose = |r: &Rig, who: Option<&str>| {
        let (who, at) = (who.map(str::to_string), r.clock.now());
        *r.tools.choice.lock().unwrap() = Some(KeeperChoice { who, at });
    };
    let next = |r: &mut Rig| {
        r.owner_says("Go on.");
        r.end_keeper();
        let s = r.keeper().unwrap();
        (s.account, s.model, s.effort)
    };
    let as_who = |account: &str, model: Option<&str>, effort: Option<&str>| {
        let text = |s: &str| s.to_string();
        (text(account), model.map(text), effort.map(text))
    };
    choose(&r, Some("codex/big@high"));
    r.tick();
    let first = r.keeper().unwrap();
    assert_eq!(
        (first.account, first.model, first.effort),
        as_who("codex-1", Some("big"), Some("high"))
    );
    assert_eq!(r.tools.effort.lock().unwrap().as_deref(), Some("high"));
    // What the owner says to one that is at work since before their choice counts too, and holds.
    let keeper = r.keeper().unwrap();
    r.clock.set(r.clock.now() + Duration::seconds(5));
    choose(&r, Some("codex/other"));
    r.clock.set(r.clock.now() + Duration::seconds(5));
    r.asks(&keeper, &["keeper", "claude/small@low"]);
    let small = as_who("claude-1", Some("small"), Some("low"));
    assert_eq!(next(&mut r), small);
    assert_eq!(next(&mut r), small);
    // The owner's later word wins, also when the next keeper is being started just then.
    r.clock.set(r.clock.now() + Duration::seconds(5));
    choose(&r, Some("codex@max"));
    assert_eq!(next(&mut r), as_who("codex-1", None, Some("max")));

    // After a failure nobody serves, and when the rest is over it is the chosen one again.
    let keeper = r.keeper().unwrap();
    r.end_as(&keeper, broken());
    assert_eq!(r.keeper(), None);
    r.pass(11);
    assert_eq!(next(&mut r), as_who("codex-1", None, Some("max")));
    r.clock.set(r.clock.now() + Duration::seconds(5));
    choose(&r, None);
    let any = next(&mut r);
    assert_eq!((any.1, any.2.as_deref()), (None, Some("high")));
}

/// The tools would think less by themselves. What somebody names wins, and in agy it can be a part of
/// the name of the model.
#[test]
fn a_session_thinks_hard_when_nobody_said_how_hard() {
    let mut r = Rig::new(&["claude-1", "codex-1", "agy-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    for (task, model, effort) in [
        ("t1", "claude", Some("high")),
        ("t2", "codex/big", Some("high")),
        ("t3", "agy", None),
        ("t4", "claude@low", Some("low")),
        ("t5", "codex@max", Some("max")),
        ("t6", "agy@low", Some("low")),
    ] {
        r.asks(&keeper, &["task", "One.", "--from", "t0", "--model", model]);
        r.until("it is at work", |r| r.worker(task).is_some());
        // What is on record is what the tool was given.
        assert_eq!(r.worker(task).unwrap().effort.as_deref(), effort, "{model}");
        assert_eq!(r.tools.effort.lock().unwrap().as_deref(), effort, "{model}");
        // What was asked for stays as it was asked.
        assert_eq!(r.task(task).model.as_deref(), Some(model));
    }
}

/// An effort that hx chose changes nothing about what a failure means.
#[test]
fn a_failure_with_the_usual_effort_is_one_without_an_effort() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    let closed = |r: &Rig, id: &str| {
        let all = r.tools.accounts.lock().unwrap();
        let account = all.iter().find(|a| a.id == id).unwrap();
        let closed: Vec<String> = account.limits.closed.keys().cloned().collect();
        closed.join(" ")
    };
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["keeper", "codex/big"]);
    r.owner_says("Go on.");
    r.end_keeper();
    let named = r.keeper().unwrap();
    assert_eq!(
        (&*named.account, named.effort.as_deref()),
        ("codex-1", Some("high"))
    );
    assert_eq!(named.next_keeper.as_deref(), Some("codex/big"));
    r.end_as(&named, broken());
    assert_eq!(closed(&r, "codex-1"), "big");

    // With an effort that was named, only the two together.
    r.pass(11);
    let keeper = r.keeper().unwrap();
    assert_eq!(
        keeper.account, "codex-1",
        "it is still the one that was named"
    );
    r.asks(&keeper, &["keeper", "claude/big@high"]);
    r.owner_says("Go on.");
    r.end_keeper();
    let named = r.keeper().unwrap();
    r.end_as(&named, broken());
    assert_eq!(closed(&r, "claude-1"), "big@high");
}

#[test]
fn look_says_who_did_the_work_and_where_the_record_is() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let ends_with = |first: &str, other: Option<&str>, words: &str| Played {
        models: Models {
            first: Some(first.to_string()),
            other: other.map(str::to_string),
        },
        ..well(words)
    };
    let look = |r: &mut Rig, model: &str, played: Played| {
        let line = ["task", "One.", "--from", "t0", "--model", model];
        let said = r.asks(&keeper, &line);
        let task = said.split(' ').next().unwrap();
        r.until("it is at work", |r| r.worker(task).is_some());
        let worker = r.worker(task).unwrap();
        r.end_as(&worker, played);
        let record = format!("\n  its record: {}\n", r.record(&worker).display());
        let look = r.asks(&keeper, &["look", task]);
        assert!(look.contains(&record), "{look}");
        look
    };
    let long = "é".repeat(SAID_MAX_BYTES);
    for (model, first, other, line) in [
        // A family: the tool picks one of it, and that is no other one.
        (
            "claude/big@low",
            "big-5-6",
            None,
            "model big, effort low; big-5-6 answered\n",
        ),
        (
            "claude",
            "big-5-6",
            None,
            "no model named, effort high; big-5-6 answered\n",
        ),
        (
            "claude/big",
            "big-5-6",
            Some("big-4-8"),
            "model big, effort high; big-4-8 answered in place of big-5-6\n",
        ),
        // It never began with the one that was named.
        (
            "claude/big-5-6",
            "big-5",
            None,
            "model big-5-6, effort high; big-5 answered in place of big-5-6\n",
        ),
        (
            "claude/big-5-6",
            "big-5-6-20261101",
            None,
            "model big-5-6, effort high; big-5-6-20261101 answered\n",
        ),
    ] {
        let look = look(&mut r, model, ends_with(first, other, "Done."));
        let line = format!(" on claude-1, started with {line}");
        assert!(look.contains(&line), "{line}: {look}");
        assert!(!look.contains("cut here"), "{look}");
    }
    let look = look(&mut r, "codex", well(&long));
    assert!(
        look.contains(" on codex-1, started with no model named, effort high\n"),
        "{look}"
    );
    let cut = "é\n[cut here by hx: all of it is in the record of the session]\n";
    assert!(look.contains(cut), "{look}");
}

/// A tool can take half a minute to answer. Nobody else waits for it.
#[test]
fn look_lists_what_an_account_offers_and_holds_up_nobody() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "One."]);
    r.tick();
    let worker = r.worker("t1").unwrap();
    r.owner_says("Use blue.");

    let tools = r.tools.clone();
    let slow = tools.is_slow.lock().unwrap();
    let answers = [
        r.sends(&keeper, &["look", "claude-1"]),
        r.sends(&worker, &["look", "codex-1"]),
    ];
    assert_eq!(
        r.asks(&worker, &["look", "t0"]),
        "version t0, from the project"
    );
    assert!(r.asks(&keeper, &["say", "I look."]).starts_with("said"));
    assert!(answers.iter().all(|a| !a.exists()));
    drop(slow);
    r.until("both have an answer", |_| {
        answers.iter().all(|a| a.exists())
    });
    let [models, silent] = answers.map(|answer| {
        let reply: Reply = serde_json::from_slice(&fs::read(answer).unwrap()).unwrap();
        assert!(reply.ok);
        reply.text
    });
    assert_eq!(
        models,
        "account\n  claude-1  not known how much is left; 1 at work\n  its tool did not say how much is left now: \
         a number here is the last reading\n  it has the owner's instructions and skills, but not \
         their connectors\nmodels, and their efforts\n  \
         big (Big 5): low, high\n  old\nThe owner wrote: \"Use blue.\""
    );
    let words = "\nits tool did not say which models it has: codex app-server timed out after 30s";
    assert!(silent.ends_with(words), "{silent}");
    assert_eq!(
        r.is_refused(&keeper, &["look", "claude-9"]),
        "there is no claude-9"
    );

    // One that has ended meanwhile gets none, and its folder stays gone.
    let slow = tools.is_slow.lock().unwrap();
    r.sends(&worker, &["look", "claude-1"]);
    r.end(&worker, "Done.");
    assert!(!r.folder(&worker).exists());
    drop(slow);
    std::thread::sleep(StdDuration::from_millis(100));
    assert!(!r.folder(&worker).exists());
}

/// Esc in the window: the keeper stops and waits for the owner. Nobody else does.
#[test]
fn the_owner_can_stop_the_keeper_alone() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "Write it."]);
    r.tick();
    let worker = r.worker("t1").unwrap();
    let now = r.clock.now();
    r.sup().interrupt_keeper(now).unwrap();
    // Not even the end of a worker starts it again.
    r.tick();
    r.end(&worker, "Written.");
    r.tick();
    assert_eq!(r.task("t1").state, TaskState::Ended);
    assert_eq!(r.keeper(), None);
    // With nobody at work there is nothing to stop.
    r.sup().interrupt_keeper(now).unwrap();

    r.owner_says("Shorter.");
    r.tick();
    let why = r.keeper().unwrap().why.unwrap();
    for part in [
        "the owner wrote",
        "t1 ended",
        "the owner stopped your last session",
    ] {
        assert!(why.contains(part), "{why}");
    }
}

/// The keeper forgets what came after that point. The workers and their work do not.
#[test]
fn the_owner_can_go_back_in_the_talk() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    let notes = r.work.join("keeper");
    let read = |file: &str| fs::read_to_string(notes.join(file)).unwrap_or_default();
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["say", "Which colour?"]);
    write(&notes, "notes.md", "asked for the colour");
    write(&notes, "notes/more.md", "red or blue");
    r.end_keeper();
    r.owner_says("Red.");
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "Paint it red."]);
    r.asks(&keeper, &["say", "Red it is."]);
    write(&notes, "notes.md", "red");
    write(&notes, "notes/more.md", "only red");
    r.tick();
    let worker = r.worker("t1").unwrap();
    r.end_keeper();
    r.owner_says("Is it done?");
    r.tick();
    write(&notes, "notes.md", "red, and they ask");
    let at_work = r.keeper().unwrap();

    // Only to what the owner said, and only while it is part of the talk.
    assert!(r.owner_goes_back("n1", "Blue.").is_err());
    assert!(r.owner_goes_back("n9", "Blue.").is_err());
    r.owner_goes_back("n2", "Blue.").unwrap();
    assert!(r.owner_goes_back("n4", "Never.").is_err());
    r.tick();
    let next = r.keeper().unwrap();
    assert_ne!(next.id, at_work.id);
    assert_eq!(read("notes.md"), "asked for the colour");
    assert_eq!(read("notes/more.md"), "red or blue");
    let prompt = r.prompt(&next);
    assert!(
        prompt.contains("you: Which colour?\nowner: Blue.\n"),
        "{prompt}"
    );
    for gone in ["owner: Red.", "Red it is.", "Is it done?"] {
        assert!(!prompt.contains(gone), "{prompt}");
    }
    assert!(prompt.contains("the owner went back to an earlier point"));
    // The worker is the same one, and its task is there to look at.
    assert_eq!(r.worker("t1").unwrap().id, worker.id);
    assert!(r.asks(&next, &["look"]).contains("t1"));

    // It has happened once: what this one writes stays.
    write(&notes, "notes.md", "blue");
    r.tick();
    assert_eq!(r.keeper().unwrap().id, next.id);
    r.end_keeper();
    assert_eq!(read("notes.md"), "blue");
    r.tick();
    let why = r.keeper().and_then(|k| k.why).unwrap_or_default();
    assert!(!why.contains("went back"), "{why}");

    // Once more, to the words that already stood in place of others: not to the notes of the one
    // that was ended then, which never heard them.
    r.owner_goes_back("n5", "Green.").unwrap();
    r.tick();
    assert_eq!(read("notes.md"), "asked for the colour");
    assert_eq!(read("notes/more.md"), "red or blue");
    assert!(r.prompt(&r.keeper().unwrap()).contains("owner: Green."));
}

/// The next keeper reads it with its age, and the talk has nothing of it.
#[test]
fn the_keeper_says_where_the_goal_stands() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert!(!r.prompt(&keeper).contains("Your status, said"));
    let kept = |r: &Rig| status(r.l()).unwrap().map(|s| s.text);
    assert_eq!(
        r.asks(&keeper, &["status", "Half is done.\n\nThe rest  by 18:00."]),
        "said"
    );
    let line = "Half is done. The rest by 18:00.";
    assert_eq!(kept(&r).as_deref(), Some(line));
    // One that is too long changes nothing.
    assert_eq!(
        r.is_refused(&keeper, &["status", &"é".repeat(201)]),
        "that is too long: a status has at most 200 characters, and this has 201"
    );
    assert_eq!(kept(&r).as_deref(), Some(line));
    assert_eq!(messages(r.l()).unwrap(), []);

    r.end_keeper();
    r.owner_says("Go on.");
    r.owner_goes_back("n1", "Stop there.").unwrap();
    r.tick();
    let keeper = r.keeper().unwrap();
    let prompt = r.prompt(&keeper);
    let it = prompt.lines().find(|l| l.starts_with("Your status, said "));
    let it = it.unwrap_or_else(|| panic!("no status in {prompt}"));
    assert!(it.ends_with(&format!(": {line}")), "{it}");
    assert_eq!(r.asks(&keeper, &["status", ""]), "taken away");
    assert_eq!(kept(&r), None);
}

/// What the owner said is always there. Of the keeper's own words the older ones are in a file.
#[test]
fn a_long_talk_is_short_in_the_prompt_and_whole_in_a_file() {
    let mut r = Rig::new(&["claude-1"]);
    let file = r.work.join("keeper/talk.md");
    // 300 characters, of more than one byte each, and what comes after them.
    let long = |n: usize| format!("{n:03}\nowner: {}END{n}", "é".repeat(289));
    let shown = |n: usize| long(n).replace('\n', "\n  ");
    let says = |r: &mut Rig, text: String| {
        let id = next_id(r.l(), "n").unwrap();
        let said = json!({"id": id, "who": "keeper", "text": text});
        let ledger = r.sup().ledger_mut();
        ledger.append("message.said", "runner", said).unwrap();
    };
    let next_prompt = |r: &mut Rig| {
        let now = r.clock.now();
        r.sup().interrupt_keeper(now).unwrap();
        r.owner_says("Go on.");
        r.tick();
        r.prompt(&r.keeper().unwrap())
    };
    r.tick();
    let of_owner = format!("Mind this: {}LAST", "word ".repeat(200));
    r.owner_says(&of_owner);
    (1..=10).for_each(|n| says(&mut r, long(n)));
    fs::write(&file, "from before").unwrap();
    let prompt = next_prompt(&mut r);
    assert!((1..=10).all(|n| prompt.contains(&format!("you: {}\n", shown(n)))));
    assert!(!prompt.contains("talk.md") && !file.exists(), "{prompt}");

    // One more, and the first is cut. Its second line is still no message of the owner.
    says(&mut r, long(11));
    let prompt = next_prompt(&mut r);
    let cut = |n: usize| format!("you: {}…\n", shown(n).split("END").next().unwrap());
    assert!(prompt.contains(&cut(1)), "{prompt}");
    assert!(prompt.contains(&format!("you: {}\n", shown(2))));
    assert!(prompt.contains("cut at `…`: the whole talk is in `talk.md`"));
    let whole = fs::read_to_string(&file).unwrap();
    assert!(whole.starts_with("The goal: Make it better.\n\nowner: Mind this"));
    assert!((1..=11).all(|n| whole.contains(&format!("you: {}\n", shown(n)))));

    // The owner goes back to here later.
    r.owner_says("Which one?");
    let here = messages(r.l()).unwrap().pop().unwrap().id;
    (12..=63).for_each(|n| says(&mut r, long(n)));
    let prompt = next_prompt(&mut r);
    assert!(
        prompt.contains("with 3 from the start left out"),
        "{prompt}"
    );
    assert!(!prompt.contains("you: 003"), "{prompt}");
    assert!((4..=53).all(|n| prompt.contains(&cut(n))));
    assert!((54..=63).all(|n| prompt.contains(&format!("you: {}\n", shown(n)))));
    assert!(prompt.contains(&of_owner) && prompt.contains("owner: Which one?\n"));
    let whole = fs::read_to_string(&file).unwrap();
    assert!((1..=63).all(|n| whole.contains(&format!("you: {}\n", shown(n)))));

    // What was taken back is in neither place, and with it goes the need for the file.
    r.owner_goes_back(&here, "This one.").unwrap();
    r.tick();
    let prompt = r.prompt(&r.keeper().unwrap());
    let whole = fs::read_to_string(&file).unwrap();
    for text in [&prompt, &whole] {
        assert!(text.contains("owner: This one.\n"), "{text}");
        assert!(!text.contains("Which one?") && !text.contains("you: 012"));
    }
    assert!(prompt.contains(&cut(1)) && !prompt.contains("from the start left out"));
    r.owner_goes_back(GOAL, "Make it smaller.").unwrap();
    r.tick();
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(!prompt.contains("talk.md") && !file.exists(), "{prompt}");

    // A few huge ones are cut too: a prompt of a megabyte starts no program on a Mac.
    let huge = "é".repeat(120_000);
    (1..=10).for_each(|n| says(&mut r, format!("{n} {huge}")));
    let prompt = next_prompt(&mut r);
    assert!(prompt.len() < 500_000, "{}", prompt.len());
    assert!(prompt.contains("you: 1 é") && prompt.contains("`talk.md`"));
    let whole = fs::read_to_string(&file).unwrap();
    assert!((1..=10).all(|n| whole.contains(&format!("you: {n} {huge}\n"))));
}

/// Also before the start: the goal gets other words, and it is the same goal with the same work.
#[test]
fn the_owner_can_put_the_goal_in_other_words() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    let notes = r.work.join("keeper/notes.md");
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "Begin."]);
    fs::write(&notes, "begun").unwrap();
    r.tick();
    let now = r.clock.now();
    r.sup().interrupt_keeper(now).unwrap();
    r.owner_says("Wait.");
    r.owner_goes_back(GOAL, "Make it faster.").unwrap();
    // Twice before anybody hears it, and over a restart of the engine.
    r.owner_goes_back(GOAL, "Make it smaller.").unwrap();
    r.start();
    r.tick();
    let next = r.keeper().unwrap();
    let prompt = r.prompt(&next);
    assert!(prompt.contains("The goal: Make it smaller.\n"), "{prompt}");
    for gone in ["Make it better.", "Make it faster.", "Wait."] {
        assert!(!prompt.contains(gone), "{prompt}");
    }
    assert_eq!(fs::read_to_string(&notes).unwrap(), "");
    assert!(matches!(
        r.task("t1").state,
        TaskState::Open | TaskState::Running
    ));
    // Once more, at once: also the one that has just started goes back.
    fs::write(&notes, "smaller").unwrap();
    r.owner_goes_back(GOAL, "Make it red.").unwrap();
    r.tick();
    assert_ne!(r.keeper().unwrap().id, next.id);
    assert_eq!(fs::read_to_string(&notes).unwrap(), "");
}

#[test]
fn an_account_can_be_taken_away_during_work() {
    for stop in [false, true] {
        let mut r = Rig::new(&["claude-1", "codex-1"]);
        r.tick();
        let keeper = r.keeper().unwrap();
        r.asks(&keeper, &["task", "One.", "--model", "claude"]);
        r.tick();
        r.asks(&keeper, &["task", "Two."]);
        r.tick();
        let on = |r: &Rig, id: &str| {
            let all = r.live().into_iter();
            all.filter(|s| s.account == id).count()
        };
        let before = on(&r, "claude-1");
        assert!(before > 0);
        {
            let mut all = r.tools.accounts.lock().unwrap();
            (all[0].selected, all[0].stop) = (false, stop);
        }
        r.tick();
        if !stop {
            assert_eq!(on(&r, "claude-1"), before, "they finish");
            continue;
        }
        assert_eq!(on(&r, "claude-1"), 0);
        // The task that named it waits, and is not lost.
        let one = r.task("t1");
        assert_eq!(one.state, TaskState::Open);
        for _ in 0..3 {
            r.tick();
        }
        assert!(r.keeper().is_some(), "another account has the keeper");
        assert_eq!(on(&r, "claude-1"), 0);
        assert!(on(&r, "codex-1") >= 2);
    }
}

/// Before an account is signed out nothing may be at work with it, in no goal.
#[test]
fn who_is_at_work_with_an_account_is_known_in_every_goal() {
    let mut r = Rig::new(&["claude-1"]);
    let mut other = r.beside("bakery");
    let root = r.top().join("root");
    assert!(!is_at_work(&root, "claude-1"));
    r.tick();
    other.tick();
    assert!(is_at_work(&root, "claude-1") && !is_at_work(&root, "claude-2"));
    r.tools.accounts.lock().unwrap()[0].stop = true;
    r.tools.accounts.lock().unwrap()[0].selected = false;
    r.tick();
    assert!(
        is_at_work(&root, "claude-1"),
        "the other goal has not ended it"
    );
    other.tick();
    assert!(!is_at_work(&root, "claude-1"));
    // One that cannot be read may have somebody.
    fs::write(other.home.join("ledger/events.jsonl"), "torn\n").unwrap();
    assert!(is_at_work(&root, "claude-1"));
    other.sup = None;
    assert!(!is_at_work(&root, "claude-1"), "nothing runs there");
}

#[test]
fn nothing_starts_on_an_account_that_is_taken_away_meanwhile() {
    let mut r = Rig::new(&["claude-1", "codex-1"]);
    let taken = Some("claude-1".to_string());
    *r.tools.taken_at_start.lock().unwrap() = taken;
    r.tick();
    r.tick();
    let all: Vec<String> = r.sessions().into_iter().map(|s| s.account).collect();
    assert_eq!(all, ["codex-1"], "and that is no failure");
}

/// As for one that the owner chose: nobody else answers, also when there is no such model.
#[test]
fn a_keeper_that_failed_as_the_one_it_named_is_tried_again_after_its_rest() {
    for at_the_start in [true, false] {
        let mut r = Rig::new(&["claude-1", "claude-2"]);
        r.tick();
        let keeper = r.keeper().unwrap();
        let name = if at_the_start { "no-such-model" } else { "big" };
        let who = format!("claude-2/{name}");
        r.asks(&keeper, &["keeper", &who]);
        r.end(&keeper, "");
        if !at_the_start {
            let keeper = r.keeper().unwrap();
            assert_eq!(keeper.model.as_deref(), Some("big"));
            r.end_as(&keeper, broken());
        }
        r.owner_says("Hello.");
        r.pass(9);
        assert_eq!((r.keeper(), r.sessions().len()), (None, 2));
        r.pass(2);
        let again = r.sessions().pop().unwrap();
        assert_eq!(
            (r.sessions().len(), again.model.as_deref()),
            (3, Some(name))
        );
        let why = again.why.unwrap();
        let failed = format!("your last session, as {who}, failed: ");
        assert!(why.contains(&failed), "{why}");
        // The owner picks another one.
        *r.tools.choice.lock().unwrap() = Some(KeeperChoice {
            who: Some("claude-1".to_string()),
            at: r.clock.now(),
        });
        if let Some(keeper) = r.keeper() {
            r.end_as(&keeper, broken());
        }
        r.tick();
        let next = r.keeper().unwrap();
        assert_eq!((&*next.account, next.model), ("claude-1", None));
    }
}

#[test]
fn a_task_can_be_given_to_one_account() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[
        &["First.", "--model", "claude-2/big"],
        &["Second.", "--from", "t0", "--model", "claude-2"],
    ]);
    let (first, second) = (r.worker("t1").unwrap(), r.worker("t2").unwrap());
    assert_eq!(
        (&*first.account, first.model.as_deref()),
        ("claude-2", Some("big"))
    );
    assert_eq!((&*second.account, second.model), ("claude-2", None));
}

#[test]
fn a_silent_worker_wakes_the_keeper_once_and_goes_on() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Long work."]]);
    r.pass(44);
    assert!(r.keeper().is_none());
    r.pass(2);
    let why = r.keeper().unwrap().why.unwrap();
    assert_eq!(why, "t1 has said nothing for a long time");
    r.end_keeper();
    // It holds up nobody, so it is not ended.
    r.pass(130);
    assert!(r.keeper().is_none() && r.worker("t1").is_some());
    // It spoke and fell silent again.
    let raw = r.home.join("sessions").join(r.worker("t1").unwrap().id);
    write(&raw, "raw/stdout.jsonl", "a line\n");
    r.pass(46);
    assert!(r.keeper().is_some());
}

/// As the tools were seen to write it.
fn retries(n: i64) -> String {
    let line = json!({"type": "system", "subtype": "api_retry", "attempt": n, "max_retries": 299,
        "error": "unknown"});
    format!("{line}\n")
}

#[test]
fn a_worker_that_only_retries_wakes_the_keeper_once() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Long work."]]);
    let worker = r.worker("t1").unwrap();
    r.pass(30);
    // It got through after one try, and thinks: that is no long time of trying.
    r.prints(&worker, "{\"type\":\"assistant\"}\n");
    r.prints(&worker, &retries(1));
    r.pass(30);
    assert!(r.keeper().is_none());
    r.prints(&worker, "{\"type\":\"assistant\"}\n");
    for n in 0..15 {
        r.prints(&worker, &retries(n));
        r.pass(1);
        assert!(r.keeper().is_none(), "{n}");
    }
    // A line that is not whole yet is nothing, and then it is one more try.
    let last = retries(54);
    let (start, end) = last.split_at(20);
    r.prints(&worker, start);
    r.pass(1);
    assert!(r.keeper().is_none());
    r.prints(&worker, end);
    r.pass(1);
    let keeper = r.keeper().unwrap();
    let why = "t1 has only been retrying for a long time: its tool gets no answer";
    assert_eq!(keeper.why.as_deref(), Some(why));
    let seen = r.asks(&keeper, &["look", "t1"]);
    assert!(
        seen.contains("  Retrying, try 54: its tool gets no answer\n"),
        "{seen}"
    );
    r.end_keeper();
    for n in 55..155 {
        r.prints(&worker, &retries(n));
        r.pass(1);
    }
    assert!(r.keeper().is_none(), "it is told once");

    // It got through, and later it is cut off again.
    r.prints(&worker, "{\"type\":\"assistant\"}\n");
    r.pass(1);
    for n in 0..17 {
        r.prints(&worker, &retries(n));
        r.pass(1);
    }
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(why));
}

#[test]
fn a_worker_that_waits_for_the_limit_of_its_plan_is_at_work() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Long work."]]);
    let worker = r.worker("t1").unwrap();
    let line = json!({"type": "system", "subtype": "api_retry", "attempt": 1,
        "error": "rate_limit", "usage_limit": {"resets_at": 1_800_000_000}});
    for _ in 0..60 {
        r.prints(&worker, &format!("{line}\n"));
        r.pass(1);
    }
    assert!(r.keeper().is_none());
}

#[test]
fn a_keeper_that_only_retries_is_ended_like_a_silent_one() {
    let mut r = Rig::new(&["codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    for n in 0..120 {
        assert_eq!(r.sessions().len(), 1, "{n}");
        let line = json!({"type": "error", "message": "Reconnecting... 4/5 (timeout)"});
        r.prints(&keeper, &format!("{line}\n"));
        r.pass(1);
    }
    assert_eq!(r.sessions()[0].end, Some(SessionEnd::Silent));
}

#[test]
fn a_silent_keeper_is_ended_and_woken_again() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    // The computer slept: nobody was silent then.
    r.clock.advance_hours(5);
    r.tick();
    assert_eq!(r.sessions().len(), 1);
    r.pass(121);
    let all = r.sessions();
    assert_eq!(all[0].end, Some(SessionEnd::Silent));
    assert_eq!((all.len(), all[1].end), (2, None));
    assert_eq!(all[1].why, all[0].why.as_deref().map(again));
}

#[test]
fn two_failures_in_a_row_end_a_task_with_the_words_of_the_tool() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.open(&[&["First."], &["Second.", "--model", "claude/no-such-model"]]);
    let first = r.worker("t1").unwrap();
    r.end_as(&first, broken());
    assert_eq!(r.ends("t1"), [(first.account, SessionEnd::Failed)]);
    // The start of the second failed on two accounts, and that is enough.
    r.tick();
    let task = r.task("t2");
    assert_eq!(task.state, TaskState::Ended);
    assert!(task.why.unwrap().contains("no such model"));
    assert_eq!(r.ends("t2").len(), 2);
    // However long it had worked.
    r.pass(11);
    let again = r.worker("t1").unwrap();
    r.end_as(&again, broken());
    assert_eq!(r.task("t1").state, TaskState::Ended);
    assert!(!r.work.join("t1").exists() && !r.work.join("t2").exists());
}

/// Starts a program that works in `folder` and that the group of its session does not hold. It
/// writes its number into the file `file`, and lives until it is ended.
fn leaves_behind(folder: &Path, file: &Path) -> u32 {
    let start = "use POSIX; fork and exit; POSIX::setsid(); open F, '>', $ARGV[0]; print F $$; \
                 close F; sleep 60";
    let mut perl = Command::new("/usr/bin/perl");
    perl.args(["-e", start]).arg(file).current_dir(folder);
    // It must not hold the output of the tests open.
    perl.stdout(Stdio::null());
    perl.stderr(Stdio::null());
    assert!(perl.status().unwrap().success());
    number_in(file)
}

fn number_in(file: &Path) -> u32 {
    let start = Instant::now();
    loop {
        let number = fs::read_to_string(file).unwrap_or_default().trim().parse();
        if let Ok(number) = number {
            return number;
        }
        assert!(start.elapsed() < StdDuration::from_secs(20), "{file:?}");
        std::thread::sleep(StdDuration::from_millis(10));
    }
}

/// One that has ended can keep its number, as a zombie, until somebody asks how it ended.
fn lives(pid: u32) -> bool {
    let mut ps = Command::new("/bin/ps");
    let out = ps.args(["-o", "stat=", "-p", &pid.to_string()]).output();
    let state = String::from_utf8(out.unwrap().stdout).unwrap();
    !matches!(state.trim().chars().next(), None | Some('Z'))
}

#[test]
fn what_a_worker_leaves_running_ends_with_its_task_and_a_terminal_is_not_touched() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."], &["Second.", "--from", "t0"]]);
    let [first, second] = ["t1", "t2"].map(|t| r.worker(t).unwrap());
    let [mine, other] = [&first, &second].map(|w| r.folder(w).join("project"));
    let deep = mine.join("été");
    fs::create_dir(&deep).unwrap();
    let left = leaves_behind(&deep, &r.top().join("left"));
    let of_another = leaves_behind(&other, &r.top().join("other"));
    // The owner looks around in a terminal of their own.
    let shell = r.top().join("shell");
    let looks = "cd \"$DEEP\" && echo $$ > \"$SHELL_ID\" && sleep 60";
    let mut terminal = Command::new("/usr/bin/script");
    // The same program takes what it starts in another way on each system.
    match cfg!(target_os = "macos") {
        true => terminal.args(["-q", "/dev/null", "/bin/sh", "-c", looks]),
        false => terminal.args(["-q", "-c", looks, "/dev/null"]),
    };
    let mut terminal = terminal
        .env("DEEP", &deep)
        // On Linux it reads the line with this one.
        .env("SHELL", "/bin/sh")
        .env("SHELL_ID", &shell)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let owner = number_in(&shell);

    r.end(&first, "Done.");
    assert_eq!([left, of_another, owner].map(lives), [false, true, true]);
    // A stop ends the rest of this goal, and what the keeper left too.
    let of_keeper = leaves_behind(&r.work.join("keeper"), &r.top().join("keeper"));
    r.stop();
    assert_eq!(
        [of_another, of_keeper, owner].map(lives),
        [false, false, true]
    );
    terminal.kill().unwrap();
    terminal.wait().unwrap();
}

/// What works in the data of an instrument can belong to its service, so its `stop` comes first.
#[test]
fn what_is_left_in_the_data_of_an_instrument_ends_after_its_stop() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "store", &[("stop", STOP)]);
    for name in ["store", "draft"] {
        fs::create_dir_all(r.data(name)).unwrap();
    }
    let of_store = leaves_behind(&r.data("store"), &r.top().join("store"));
    let of_draft = leaves_behind(&r.data("draft"), &r.top().join("draft"));
    r.stop();
    let stops = r.data("store").join("stops");
    r.until("the stop runs", |_| stops.exists());
    assert!(lives(of_store) && !r.is_over());
    write(&r.data("store"), "over", "");
    r.until("it is over", Rig::is_over);
    assert_eq!([of_store, of_draft].map(lives), [false, false]);

    // Without an instrument in use nothing has to come first.
    r.goes_on();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["instrument", "store", "--drop", "Enough."]);
    r.until("it is off", |r| {
        !r.service_dir("store").join("stop/pid.json").exists()
    });
    r.tick();
    let of_draft = leaves_behind(&r.data("draft"), &r.top().join("draft"));
    r.stop();
    assert!(!lives(of_draft) && r.is_over());
}

#[test]
fn a_folder_that_could_not_be_kept_stays() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."]]);
    let worker = r.worker("t1").unwrap();
    let folder = r.folder(&worker);
    // hx does not follow a link, so it cannot keep what is behind this one.
    fs::rename(folder.join("project"), folder.join("moved")).unwrap();
    std::os::unix::fs::symlink("moved", folder.join("project")).unwrap();
    r.end(&worker, "Done.");
    let task = r.task("t1");
    assert_eq!(task.state, TaskState::Ended);
    let why = task.why.unwrap();
    assert!(why.starts_with("its work could not be kept: "), "{why}");
    assert_eq!(fs::read_to_string(folder.join("moved/n")).unwrap(), "4\n");
}

#[test]
fn a_task_that_is_stopped_before_it_goes_on_leaves_no_folder() {
    let mut r = Rig::new(&["claude-1"]);
    r.open(&[&["First."]]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half.txt", "half");
    r.end_as(&worker, limit(r.clock.now() + Duration::minutes(5)));
    assert!(r.folder(&worker).exists(), "it goes on in there");
    r.clock.advance_mins(6);
    r.close_account("claude-1", "big", r.clock.now() + Duration::hours(1));
    r.tick();
    let worker = r.worker("t1").unwrap();
    r.owner_says("Stop it.");
    r.tick();
    r.end_as(&worker, limit(r.clock.now() + Duration::minutes(5)));
    let keeper = r.keeper().unwrap();
    assert_eq!(
        r.asks(&keeper, &["stop", "t1", "not needed"]),
        "t1 is stopped; its work is kept as t1.1"
    );
    assert!(!r.folder(&worker).exists());
}

/// A program that is at work until the test ends it.
const LONG: &str = "#!/bin/sh\necho begun >> \"$HX_DATA/begun\"\necho half\nsleep 300\n";

#[test]
fn whatever_ends_the_engine_ends_the_agents_the_calls_and_the_services() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let stop = "#!/bin/sh\ntouch stopped\n";
    r.instrument(&keeper, "page", &[("serve", SERVE), ("stop", stop)]);
    r.instrument(&keeper, "bench", &[("run", LONG)]);
    r.runs(&keeper, &["bench"]);
    r.service_says("page", "hello");
    let groups = [
        pid_of(&r, &keeper),
        r.call_group("c1"),
        group_in(&r.service_dir("page")),
    ];
    r.run(true);
    assert!(!groups.iter().any(|g| is_process_group_alive(*g)));
    assert_eq!(r.live(), []);
    assert_eq!(r.ended("c1").0, "cut off: hx was stopped");
    // Only the owner, the keeper and the end of the goal end an instrument for good.
    assert!(!r.data("page").join("stopped").exists());
}

#[test]
fn a_stop_ends_everything_and_going_on_takes_it_up_again() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "Write it."]);
    r.instrument(&keeper, "bench", &[("run", LONG)]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half.txt", "half");
    r.runs(&worker, &["--version", ".", "bench"]);
    let begun = r.data("bench").join("begun");
    r.until("the call runs", |_| begun.exists());
    let mut groups: Vec<u32> = [&keeper, &worker].map(|s| pid_of(&r, s)).to_vec();
    groups.push(r.call_group("c1"));
    assert!(groups.iter().all(|g| is_process_group_alive(*g)));

    r.stop();
    assert!(!groups.iter().any(|g| is_process_group_alive(*g)));
    assert_eq!(r.live(), []);
    assert_eq!(r.ends("t1"), [(worker.account, SessionEnd::Stopped)]);
    assert_eq!(r.task("t1").state, TaskState::Open);
    let end = ("cut off: hx was stopped".to_string(), "half".to_string());
    assert_eq!(r.ended("c1"), end);
    r.tick();
    assert!(r.is_over());
    assert_eq!(r.live(), []);

    let home = r.home.clone();
    r.sup = None;
    let on = OwnerCommand::Resume;
    assert!(send_owner_command(&home, on, StdDuration::ZERO).unwrap().ok);
    r.start();
    r.tick();
    assert!(r.keeper().is_some() && r.worker("t1").is_some());
    // The call is not started again: that could do a thing twice.
    r.pass(3);
    assert_eq!(fs::read_to_string(begun).unwrap(), "begun\n");
    assert_eq!(calls(r.l()).unwrap().len(), 1);
}

/// The owner lets what is at work end, through the same way as the window.
fn lets_it_finish(r: &mut Rig) {
    let home = r.home.clone();
    let finish = OwnerCommand::Finish;
    let sent = std::thread::spawn(move || {
        send_owner_command(&home, finish, StdDuration::from_secs(30)).unwrap()
    });
    r.until("the engine has heard it", |_| sent.is_finished());
    assert!(sent.join().unwrap().ok);
}

#[test]
fn what_is_at_work_ends_by_itself_and_nothing_new_starts() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.home.join("go");
    r.instrument(&keeper, "bench", &[("run", &once(&go, "echo 5"))]);
    r.asks(&keeper, &["task", "Write it."]);
    let worker = r.worker("t1").unwrap();
    lets_it_finish(&mut r);
    assert!(!r.home.join("STOP").exists());
    assert!(r.keeper().is_some() && r.worker("t1").is_some());

    // The keeper that is at work ends its turn. What it gives out waits, and it starts no call.
    let opened = r.asks(&keeper, &["task", "Look at it.", "--from", "t0"]);
    assert!(opened.contains("waits until the owner lets"), "{opened}");
    let why = r.is_refused(&keeper, &["run", "bench"]);
    assert!(why.contains("nothing new is started"), "{why}");
    r.end(&keeper, "");
    // A worker can still measure what it does.
    r.runs(&worker, &["bench"]);
    r.end(&worker, "Written.");
    r.pass(3);
    // Its call goes on without it, and neither its end nor an open task starts anybody.
    assert_eq!(r.live(), []);
    assert_eq!(r.task("t1").state, TaskState::Ended);
    assert_eq!(r.task("t2").state, TaskState::Open);
    assert!(!r.home.join("STOP").exists());

    fs::write(&go, "").unwrap();
    r.until("the goal stops", |r| r.home.join("STOP").exists());
    assert!(!r.home.join("FINISH").exists());
    r.tick();
    assert!(r.is_over());
    assert_eq!(r.live(), []);
    // Nothing was cut off by hx.
    assert_eq!(r.ends("t1"), [(worker.account, SessionEnd::Ended)]);
    assert_eq!(r.ended("c1"), ("ended".to_string(), "5".to_string()));

    let on = OwnerCommand::Resume;
    r.sup = None;
    assert!(
        send_owner_command(&r.home, on, StdDuration::ZERO)
            .unwrap()
            .ok
    );
    r.start();
    r.tick();
    let why = r.keeper().unwrap().why.unwrap();
    assert!(
        why.contains("t1 ended") && why.contains("c1 (bench"),
        "{why}"
    );
    assert!(r.worker("t2").is_some());
}

#[test]
fn the_owner_is_answered_while_the_work_ends() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.open(&[&["Write it."]]);
    let worker = r.worker("t1").unwrap();
    lets_it_finish(&mut r);
    r.owner_says("How long?");
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
    let prompt = r.home.join("sessions").join(&keeper.id).join("prompt.md");
    let prompt = fs::read_to_string(prompt).unwrap();
    assert!(prompt.contains("The owner lets what is at work end"));
    // The goal stops when both have ended, and not before.
    r.end(&worker, "Written.");
    assert!(!r.home.join("STOP").exists());
    r.end(&keeper, "");
    assert!(r.home.join("STOP").exists());
    assert_eq!(r.ends("t1"), [(worker.account, SessionEnd::Ended)]);
}

#[test]
fn a_slow_stop_can_be_taken_back_or_made_quick() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.open(&[&["Write it."]]);
    let says = |r: &mut Rig, command: OwnerCommand| {
        let home = r.home.clone();
        let sent = std::thread::spawn(move || {
            send_owner_command(&home, command, StdDuration::from_secs(30)).unwrap()
        });
        r.until("it is heard", |_| sent.is_finished());
        assert!(sent.join().unwrap().ok);
    };
    let is_there = |r: &Rig| ["FINISH", "STOP"].map(|file| r.home.join(file).exists());

    says(&mut r, OwnerCommand::Finish);
    assert_eq!(is_there(&r), [true, false]);
    says(&mut r, OwnerCommand::Resume);
    assert_eq!(is_there(&r), [false, false]);
    let worker = r.worker("t1").unwrap();
    r.end(&worker, "Written.");
    r.tick();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("t1 ended"));

    says(&mut r, OwnerCommand::Finish);
    says(&mut r, OwnerCommand::Stop);
    assert_eq!(is_there(&r), [false, true]);
    assert_eq!(r.live(), []);

    // Another goal is talked about at once, and the talk does not stop by itself.
    r.goes_on();
    says(&mut r, OwnerCommand::Finish);
    let decision = OwnerDecision::Goal { text: None };
    says(&mut r, OwnerCommand::Decide { decision });
    r.pass(2);
    assert_eq!(is_there(&r), [false, false]);
}

/// What was at work is lost with hx, so there is nothing left to wait for.
#[test]
fn a_slow_stop_holds_after_a_crash_and_without_an_engine() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Write it."]]);
    lets_it_finish(&mut r);
    r.start();
    r.tick();
    assert!(r.home.join("STOP").exists() && !r.home.join("FINISH").exists());
    assert_eq!(r.live(), []);
    assert_eq!(r.task("t1").state, TaskState::Open);

    r.goes_on();
    r.sup = None;
    let finish = OwnerCommand::Finish;
    let sent = send_owner_command(&r.home, finish, StdDuration::ZERO);
    assert!(sent.unwrap().ok);
    assert!(r.home.join("STOP").exists() && !r.home.join("FINISH").exists());
}

#[test]
fn after_a_crash_nothing_runs_twice_and_no_work_is_lost() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.owner_says("Hello.");
    r.open(&[&["Write it."]]);
    let worker = r.worker("t1").unwrap();
    let group = pid_of(&r, &worker);
    write(&r.folder(&worker), "project/half.txt", "half");
    // A request of a session that is gone is not answered any more.
    write(&r.folder(&worker), "outbox/1-1.json", "{}");
    // Its stream stays, and says that another model answered.
    let model = |name: &str| json!({"type": "assistant", "message": {"model": name}});
    let stream = format!("{}\n{}\n", model("big-5-6"), model("big-4-8"));
    fs::write(r.record(&worker), stream).unwrap();
    r.start();
    let lost = r.sessions().into_iter().find(|s| s.id == worker.id);
    let lost = lost.unwrap();
    assert_eq!(lost.answered.as_deref(), Some("big-4-8"));
    assert_eq!(lost.in_place_of.as_deref(), Some("big-5-6"));
    assert!(!is_process_group_alive(group));
    assert_eq!(r.ends("t1"), [(worker.account, SessionEnd::Lost)]);
    assert_eq!(r.task("t1").state, TaskState::Open);
    assert_eq!(r.version("t1.1").task, "t1");
    r.tick();
    let again = r.worker("t1").unwrap();
    assert!(r.folder(&again).join("project/half.txt").exists());
    assert!(!r.folder(&again).join("outbox/1-1.json").exists());
    // The keeper had ended before, and knows what the owner said.
    assert!(r.keeper().is_none());
}

#[test]
fn a_process_with_the_same_number_is_not_ours() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Write it."]]);
    let worker = r.worker("t1").unwrap();
    let file = r.home.join("sessions").join(&worker.id).join("pid.json");
    let group = pid_of(&r, &worker);
    let leader = json!({"group": group, "started": "Thu Jan  1 00:00:00 1970"});
    fs::write(file, leader.to_string()).unwrap();
    r.start();
    assert!(is_process_group_alive(group));
    stop_process_group(group, StdDuration::from_millis(200));
}

// --- requests -------------------------------------------------------------------------------------

#[test]
fn a_worker_has_the_instruments_and_nothing_else_of_the_keeper() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Write it."]]);
    let worker = r.worker("t1").unwrap();
    for line in [
        &["task", "More."][..],
        &["stop", "t1", "why"],
        &["give", "t0", "Done."],
        &["say", "Hello."],
        &["status", "Half is done."],
        &["wait", "3d"],
        &["keeper", "claude-1"],
        &["instrument", "bench", "--drop", "Not needed."],
    ] {
        let said = r.is_refused(&worker, line);
        let has = "you have look, run, wait c7, stop c7 for a call of yours, and instrument \
                   without --drop";
        assert_eq!(said, format!("that is for the keeper; {has}"));
    }
    assert!(r.asks(&worker, &["look"]).contains("running\n  t1  "));
    assert!(r.asks(&worker, &["look", "t1"]).contains("Write it."));
    // The owner's words are for the keeper.
    r.owner_says("Secret.");
    assert!(!r.asks(&worker, &["look"]).contains("Secret."));

    // It builds an instrument, calls it, and ends the call.
    r.instrument(&worker, "bench", &[("run", LONG)]);
    r.runs(&worker, &["bench"]);
    let said = r.asks(&worker, &["stop", "c1", "too slow"]);
    assert_eq!(said, "c1 is stopped");
}

/// The keeper waits for its own calls, and would never hear that somebody else ended one.
#[test]
fn a_worker_ends_no_call_of_another_and_the_keeper_hears_what_it_put_in_use() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", LONG)]);
    r.runs(&keeper, &["bench"]);
    r.asks(&keeper, &["task", "First."]);
    r.asks(&keeper, &["task", "Second."]);
    r.end(&keeper, "");
    let [first, second] = ["t1", "t2"].map(|t| r.worker(t).unwrap());
    r.runs(&first, &["bench"]);
    for (id, whose) in [("c1", "the keeper"), ("c2", "t1")] {
        assert_eq!(
            r.is_refused(&second, &["stop", id, "It is in the way."]),
            format!("{id} is a call of {whose}: only the keeper can stop it")
        );
    }

    // A new set is no reason by itself, and is told with the next one.
    r.instrument(&second, "bench", &[]);
    r.pass(3);
    assert!(r.keeper().is_none());
    let look = r.asks(&second, &["look"]);
    assert!(look.contains("\n  bench  o2, since "), "{look}");
    assert!(look.contains(" by t2: It helps.\n"), "{look}");
    let look = r.asks(&second, &["look", "bench"]);
    assert!(look.starts_with("bench, o2, put in use "), "{look}");
    assert_eq!(look.matches(" by t2").count(), 2, "{look}");
    r.end(&first, "Done.");
    r.tick();
    let keeper = r.keeper().unwrap();
    let why = "t1 ended; t2 put bench in use as o2";
    assert_eq!(keeper.why.as_deref(), Some(why));
    for id in ["c1", "c2"] {
        assert_eq!(
            r.asks(&keeper, &["stop", id, "Enough."]),
            format!("{id} is stopped")
        );
    }
    r.asks(&keeper, &["instrument", "bench", "--drop", "Enough."]);
    r.end(&keeper, "");
    r.pass(3);
    assert!(r.keeper().is_none());
}

/// What the keeper has read to its end is told once. An answer that came late may have had no reader.
#[test]
fn the_keeper_is_not_woken_for_an_end_that_it_has_read() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let (go, half) = (r.top().join("go"), r.top().join("half"));
    let then = format!("ask wake half; touch '{}'; echo 5", half.display());
    r.instrument(&keeper, "bench", &[("run", &once(&go, &then))]);
    r.asks(&keeper, &["task", "First."]);
    r.asks(&keeper, &["task", "Second."]);
    let first = r.worker("t1").unwrap();
    r.runs(&first, &["bench"]);
    r.runs(&keeper, &["bench"]);
    r.runs(&keeper, &["bench"]);
    // It is asked before the end and answered after it.
    let folder = r.folder(&keeper);
    let mut waits = Command::new(folder.join("ask"));
    let waits = waits.args(["wait", "c2"]).stdout(Stdio::piped()).spawn();
    let waits = std::thread::spawn(move || waits.unwrap().wait_with_output().unwrap());
    r.until("it waits", |_| {
        let taken = fs::read_dir(folder.join("outbox")).unwrap().flatten();
        let mut names = taken.map(|e| e.file_name().into_string().unwrap());
        names.any(|name| name.ends_with(".taken"))
    });
    fs::write(&go, "").unwrap();
    r.until("the wait ends", |_| waits.is_finished());
    assert!(waits.join().unwrap().stdout.ends_with(b"it printed:\n5\n"));
    for id in ["c1", "c3"] {
        r.ended(id);
    }
    r.end(&first, "# Report\n\nIt works.");
    r.client(&keeper, &["look", "t1"], "");
    // This one is over: the answer comes at once.
    r.client(&keeper, &["wait", "c3"], "");
    // The list of all does not count: one line of it may be all that the keeper reads.
    let all = r.client(&keeper, &["look"], "");
    let all = String::from_utf8(all.stdout).unwrap();
    assert!(all.contains("\n  c2  bench: 5\n"), "{all}");
    r.end(&keeper, "");
    let next = r.keeper().unwrap();
    let why = next.why.clone().unwrap();
    let mut why: Vec<&str> = why.split("; ").collect();
    // Which of the two spoke first is chance.
    why.sort();
    let left = [
        "c1 (bench) says: half",
        "c2 (bench) ended: 5",
        "c2 (bench) says: half",
    ];
    assert_eq!(why, left);
    r.client(&next, &["look", "c1"], "");
    r.end(&next, "");
    r.pass(3);
    assert!(r.keeper().is_none());
}

#[test]
fn an_answer_that_nobody_printed_or_a_session_that_was_cut_off_loses_no_news() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", "#!/bin/sh\necho 5\n")]);
    r.asks(&keeper, &["task", "First."]);
    r.asks(&keeper, &["task", "Second."]);
    r.end(&keeper, "");
    let first = r.worker("t1").unwrap();
    r.instrument(&first, "bench", &[]);
    r.end(&first, "Done.");
    r.tick();
    let keeper = r.keeper().unwrap();
    r.runs(&keeper, &["bench"]);
    r.ended("c1");
    // Printed, but this one is cut off.
    assert!(r.client(&keeper, &["look", "c1"], "").status.success());
    r.end_as(&keeper, limit(r.clock.now() + Duration::hours(3)));
    let next = r.keeper().unwrap();
    let why = "t1 ended; c1 (bench) ended: 5; t1 put bench in use as o2";
    assert_eq!(next.why, Some(again(why)));
    // The tool broke the command off: the answer stays where it is.
    r.runs(&next, &["bench"]);
    r.ended("c2");
    assert!(r.sends(&next, &["look", "c2"]).exists());
    r.end(&next, "");
    let last = r.keeper().unwrap();
    assert_eq!(last.why.as_deref(), Some("c2 (bench) ended: 5"));
}

#[test]
fn the_answers_to_the_keeper() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.tick();
    let k = r.keeper().unwrap();
    assert_eq!(r.asks(&k, &["task", "First."]), "t1 is open, from t0");
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half.txt", "half");
    assert_eq!(
        r.asks(&k, &["stop", "t1", "wrong direction"]),
        "t1 is stopped; its work is kept as t1.1"
    );
    assert_eq!(r.task("t1").why.as_deref(), Some("wrong direction"));
    assert_eq!(
        r.is_refused(&k, &["stop", "t1", "again"]),
        "t1 has already ended"
    );
    assert_eq!(
        r.is_refused(&k, &["stop", "t9", "why"]),
        "there is no task t9"
    );

    let refused: [(&[&str], &str); 14] = [
        (&["task", "More."], "say --from"),
        (&["task", "More.", "--from", "t9"], "there is no version t9"),
        (
            &["task", "More.", "--from", "t0", "--model", "codex"],
            "no account of codex is selected",
        ),
        (
            &["task", "More.", "--from", "t0", "--model", "other/x"],
            "say claude, codex, agy or an account of ./ask look, with /NAME for a model and \
             @EFFORT after it",
        ),
        (
            &["instrument", "bench", "--drop", "x"],
            "there is no instrument bench in use",
        ),
        (
            &["instrument", "c7", "x"],
            "a name has only letters, digits, - and _, and is not like an ID such as t3 or c7",
        ),
        (&["run", "bench"], "there is no instrument bench in use"),
        (&["stop", "t1.1", "x"], "there is no task t1.1"),
        (&["stop", "c9", "x"], "there is no call c9"),
        (&["wait", "c9"], "there is no call c9"),
        (&["look", "c9"], "there is no call c9"),
        (
            &["wake", "Me."],
            "wake is for the programs of an instrument",
        ),
        (&["give", "t9", "Done."], "there is no version t9"),
        (&["look", "t9"], "there is no t9"),
    ];
    for (line, said) in refused {
        assert_eq!(r.is_refused(&k, line), said, "{line:?}");
    }
    assert_eq!(tasks(r.l()).unwrap().len(), 1);
    assert_eq!(instruments(r.l()).unwrap(), []);
    let look = r.asks(&k, &["look"]);
    for line in [
        "accounts\n  claude-1  not known how much is left; 1 at work\n",
        "\nno instrument is in use\n",
        "\nended\n  t1  stopped: wrong direction",
    ] {
        assert!(look.contains(line), "{line}: {look}");
    }
    let look = r.asks(&k, &["look", "t1"]);
    assert_eq!(
        look,
        format!(
            "t1, from t0, stopped\nFirst.\nwhy it is stopped: wrong direction\nsession w2 on {}, \
             started with no model named, effort high\n  its record: {}\nversion t1.1, from t0",
            worker.account,
            r.record(&worker).display()
        )
    );

    let wait = r.asks(&k, &["wait", "12h"]);
    assert!(wait.starts_with("you are started again on "), "{wait}");
    assert!(
        wait.ends_with(", or earlier if something happens"),
        "{wait}"
    );
    r.end(&k, "");
    r.pass(3);
    assert_eq!(r.live(), []);
    r.clock.advance_hours(12);
    r.tick();
    let why = r.keeper().unwrap().why.unwrap();
    assert_eq!(why, "the time you asked for has come");
}

#[test]
fn an_answer_carries_what_the_owner_wrote_meanwhile() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.owner_says("Use blue.");
    r.owner_says("And green.");
    assert_eq!(
        r.asks(&keeper, &["say", "I begin."]),
        "said\nThe owner wrote: \"Use blue.\"\nThe owner wrote: \"And green.\""
    );
    assert_eq!(r.asks(&keeper, &["say", "Yes."]), "said");
    r.end(&keeper, "");
    // Once more: hx does not know whether it did anything with that.
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("the owner wrote"));
    r.end_keeper();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
}

/// Where an image is stands beside the words of the owner that name it, and nowhere else.
#[test]
fn the_keeper_is_told_where_the_images_of_the_owner_are() {
    let mut r = Rig::new(&["claude-1"]);
    let folder = r.home.join("images");
    let told = |name: &str| {
        let folder = folder.display();
        format!("the file N in `{folder}`, such as `{name}`.")
    };
    write(&r.home, "images/1.png", "");
    write(&r.home, "images/2.jpg", "");
    r.tick();
    let keeper = r.keeper().unwrap();
    assert!(!r.prompt(&keeper).contains("[image N]"));
    r.owner_says("Like [image 1].");
    let said = r.asks(&keeper, &["say", "I look at [image 2]."]);
    let wrote = "said\nThe owner wrote: \"Like [image 1].\"\n`[image N]` in the owner's words";
    assert!(said.starts_with(wrote), "{said}");
    assert!(said.contains(&told("1.png")), "{said}");
    assert_eq!(r.asks(&keeper, &["say", "Yes."]), "said");
    r.end(&keeper, "");
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(prompt.contains("owner: Like [image 1].\n"));
    assert!(prompt.contains(&told("1.png")), "{prompt}");

    // Nothing is said of one that is not there.
    r.owner_goes_back(GOAL, "Make [image 3].").unwrap();
    r.tick();
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(!prompt.contains("[image N]"), "{prompt}");
    r.owner_goes_back(GOAL, "Make [image 2].").unwrap();
    r.tick();
    let prompt = r.prompt(&r.keeper().unwrap());
    assert!(prompt.contains(&told("2.jpg")), "{prompt}");
}

/// A tool ends a command that takes long, and nobody reads what hx answers it later.
#[test]
fn what_the_owner_wrote_is_not_lost_in_an_answer_that_comes_late() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    r.instrument(&keeper, "bench", &[("run", &once(&go, "echo 5"))]);
    r.runs(&keeper, &["bench"]);
    let late = r.sends(&keeper, &["wait", "c1"]);
    r.owner_says("Use blue.");
    fs::write(&go, "").unwrap();
    r.ended("c1");
    let words = "\nThe owner wrote: \"Use blue.\"";
    assert!(fs::read_to_string(late).unwrap().contains("Use blue."));
    assert_eq!(r.asks(&keeper, &["say", "Hm."]), format!("said{words}"));
    assert_eq!(r.asks(&keeper, &["say", "Yes."]), "said");
}

#[test]
fn what_the_owner_wrote_to_a_session_that_is_cut_off_is_said_again() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.tick();
    r.end_keeper();
    let keeper = r.keeper().unwrap();
    r.owner_says("Use blue.");
    // It has heard it, and could do nothing with it.
    let said = r.asks(&keeper, &["say", "I begin."]);
    assert!(said.ends_with("The owner wrote: \"Use blue.\""), "{said}");
    r.end_as(&keeper, limit(r.clock.now() + Duration::hours(3)));
    let next = r.keeper().unwrap();
    assert_eq!(next.why.as_deref(), Some(&*again("the owner wrote")));
    assert!(r.prompt(&next).contains("owner: Use blue.\n"));
    assert_eq!(r.asks(&next, &["say", "Blue."]), "said", "not twice");
}

#[test]
fn a_broken_request_is_thrown_away_and_the_next_one_is_answered() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let outbox = r.folder(&keeper).join("outbox");
    let good = json!({"id": "other", "ask": {"verb": "look"}}).to_string();
    write(&outbox, "1-1.json", "not json");
    write(
        &outbox,
        "1-2.json",
        &json!({"id": "1-2", "ask": {"verb": "win"}}).to_string(),
    );
    write(&outbox, "1-3.json", &good);
    write(&outbox, "1-4.json", &"x".repeat(300 * 1024));
    let secret = r.home.join("goal.json");
    std::os::unix::fs::symlink(&secret, outbox.join("1-5.json")).unwrap();
    assert_eq!(r.asks(&keeper, &["say", "Hello."]), "said");
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);
    assert!(secret.exists());
    assert_eq!(
        fs::read_dir(r.folder(&keeper).join("inbox"))
            .unwrap()
            .count(),
        1
    );
}

// --- instruments and their calls ------------------------------------------------------------------

const FOUR: [&str; 4] = ["claude-1", "claude-2", "claude-3", "claude-4"];

/// A shell script that first waits for the file `go`.
fn once(go: &Path, then: &str) -> String {
    let go = go.display();
    format!("#!/bin/sh\nwhile [ ! -e '{go}' ]; do sleep 0.02; done\n{then}\n")
}

#[test]
fn a_goal_needs_no_instrument() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    assert!(!r.prompt(&worker).contains("instrument"));
    let look = r.asks(&keeper, &["look"]);
    assert!(look.contains("\nno instrument is in use\n"), "{look}");
    r.end(&worker, "Done.");
    r.end(&keeper, "");
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("t1 ended"));
}

#[test]
fn three_instruments_one_of_them_a_service_and_ten_calls_of_one_at_once() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    // Each writes a file of the same name in its own folder.
    let run = once(&go, "cat mine").replacen("\n", "\necho \"$1\" > mine\n", 1);
    r.instrument(&keeper, "bench", &[("run", &run)]);
    write(&r.draft("taste"), "README.md", "It must sound like rain.\n");
    r.instrument(&keeper, "taste", &[]);
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    let prompt = r.prompt(&worker);
    for (name, set) in [("bench", "o1"), ("taste", "o2"), ("page", "o3")] {
        let files = r.home.join("instruments").join(set);
        let line = format!("{name} in `{}`: It helps.\n", files.display());
        assert!(prompt.contains(&line), "{prompt}");
    }
    assert!(!prompt.contains("judge"));

    for n in 1..=10 {
        let who = if n % 2 == 0 { &keeper } else { &worker };
        assert_eq!(r.runs(who, &["bench", &n.to_string()]), format!("c{n}"));
    }
    assert_eq!(r.service_says("page", "hello"), "it is up");
    let look = r.asks(&keeper, &["look"]);
    let has = |line: &str| look.lines().any(|l| l.trim().starts_with(line));
    for line in ["bench  o1, since ", "taste  o2, since ", "page  o3, since "] {
        assert!(has(line), "{line}: {look}");
    }
    assert!(look.contains(", running: It helps."), "{look}");
    assert!(has("c1  bench, by t1, 0 min") && has("c10  bench, by the keeper, 0 min"));
    assert!(calls(r.l()).unwrap().iter().all(|c| c.end.is_none()));

    fs::write(&go, "").unwrap();
    for n in 1..=10 {
        let end = ("ended".to_string(), n.to_string());
        assert_eq!(r.ended(&format!("c{n}")), end);
    }
    let why = "taste has no run that can start";
    assert_eq!(r.is_refused(&keeper, &["run", "taste"]), why);
}

#[test]
fn a_call_gets_what_it_is_given_as_it_is() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let run = "#!/bin/sh\necho \"$HX_DATA\"\necho \"$HX_CALL\"\npwd\necho \"$HX_VERSION\"\n\
               echo \"fast $CLAUDE_CODE_DISABLE_FAST_MODE\"\ncat n\nprintf '<%s>' \"$@\"\necho\ncat\n";
    r.instrument(&keeper, "bench", &[("run", run)]);
    let given = ["--fast", "two words", "", "--", "--version", "*", "$HOME\n"];
    let line = [
        &["run", "--version", "hx/t0", "--stdin", "bench"],
        &given[..],
    ]
    .concat();
    let said = r.client(&keeper, &line, "one\n  two\n");
    let answer = "c1 is running; ./ask wait c1 waits for its end\n";
    assert_eq!(String::from_utf8_lossy(&said.stdout), answer);
    assert_eq!(r.ended("c1"), ("ended".to_string(), "two".to_string()));

    let dir = r.call_dir("c1");
    let printed = fs::read_to_string(dir.join(".hx/out")).unwrap();
    let copy = dir.join(".hx/version");
    let places = [&r.data("bench"), &dir, &copy].map(|p| format!("{}\n", p.display()));
    let given: String = given.iter().map(|word| format!("<{word}>")).collect();
    assert_eq!(
        printed,
        format!("{}t0\nfast 1\n4\n{given}\none\n  two\n", places.concat())
    );
    // The folder stays, without the copy.
    assert!(dir.is_dir() && !copy.exists());
    assert_eq!(r.call("c1").version.as_deref(), Some("t0"));

    // Without these options: no version, and an input that is empty.
    let run = "#!/bin/sh\ncat\necho \"${HX_VERSION-none} $(pwd)\"\n";
    r.instrument(&keeper, "bench", &[("run", run)]);
    let said = r.client(&keeper, &["run", "bench"], "not for it");
    assert_eq!(said.status.code(), Some(0));
    let here = format!("none {}", r.call_dir("c2").display());
    assert_eq!(r.ended("c2").1, here.chars().take(200).collect::<String>());
    let printed = fs::read_to_string(r.call_dir("c2").join(".hx/out")).unwrap();
    assert_eq!(printed, format!("{here}\n"));
}

#[test]
fn a_call_has_its_own_copy_of_a_version_which_outlives_the_folder_of_the_worker() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    let run = once(
        &go,
        "cat n; echo changed > n; cat n >&2; tail -1 half; echo of $HX_VERSION",
    );
    r.instrument(&keeper, "bench", &[("run", &run)]);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    let project = r.folder(&worker).join("project");
    write(&project, "n", "5\n");
    write(&project, "half", "half\n");
    assert_eq!(r.runs(&worker, &["--version", ".", "bench"]), "c1");
    // What it writes afterwards is not in that version.
    write(&project, "n", "6\n");
    r.end(&worker, "Done.");
    assert!(!r.folder(&worker).exists());
    assert_eq!(r.call("c1").end, None);
    // A task stands for its last version.
    r.runs(&keeper, &["--version", "t1", "bench"]);
    fs::write(&go, "").unwrap();
    for (id, version, n) in [("c1", "t1.1", "5"), ("c2", "t1.2", "6")] {
        assert_eq!(r.ended(id).1, format!("of {version}"));
        let desk = r.call_dir(id).join(".hx");
        let printed = fs::read_to_string(desk.join("out")).unwrap();
        assert_eq!(printed, format!("{n}\nhalf\nof {version}\n"));
        assert!(!desk.join("version").exists());
        assert_eq!(r.call(id).version.as_deref(), Some(version));
    }
    let look = r.asks(&keeper, &["look", "t1"]);
    assert!(
        look.ends_with(
            "version t1.1, from t0\n  c1  bench: of t1.1\n\
             version t1.2, from t0\n  c2  bench: of t1.2"
        ),
        "{look}"
    );
    assert_eq!(
        r.is_refused(&keeper, &["run", "--version", "t9", "bench"]),
        "there is no version t9"
    );
}

#[test]
fn a_long_call_blocks_nobody_and_is_told_once_at_its_end() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    let run = once(
        &go,
        "echo 'The first half drags.'; echo; echo 'The end is good.'",
    );
    r.instrument(&keeper, "bench", &[("run", &run)]);
    r.runs(&keeper, &["bench"]);
    r.end(&keeper, "");
    // No time is too long for it, and it is no reason to wake anybody.
    r.pass(300);
    assert_eq!(r.live(), []);
    r.owner_says("How is it?");
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
    let look = r.asks(&keeper, &["look", "c1"]);
    assert!(
        look.starts_with("c1, bench, o1, by the keeper\nstarted "),
        "{look}"
    );
    assert!(look.contains(", is running\n"), "{look}");
    r.asks(&keeper, &["task", "Meanwhile."]);
    assert!(r.worker("t1").is_some());
    r.end(&keeper, "");
    assert!(r.keeper().is_none());

    fs::write(&go, "").unwrap();
    r.until("the keeper hears of it", |r| r.keeper().is_some());
    let keeper = r.keeper().unwrap();
    let why = "c1 (bench) ended: The end is good.";
    assert_eq!(keeper.why.as_deref(), Some(why));
    let look = r.asks(&keeper, &["look", "c1"]);
    let printed = ": ended\nits folder: ";
    assert!(look.contains(printed), "{look}");
    let printed = "\nit printed:\nThe first half drags.\n\nThe end is good.";
    assert!(look.ends_with(printed), "{look}");
    r.end(&keeper, "");
    r.pass(10);
    assert!(r.keeper().is_none(), "it is told once");
}

#[test]
fn a_worker_that_waits_for_its_call_hears_its_end_and_the_keeper_is_not_woken() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    let run = once(&go, "echo so far; echo 'no such tool' >&2; exit 3");
    r.instrument(&keeper, "bench", &[("run", &run)]);
    r.asks(&keeper, &["task", "First."]);
    r.end(&keeper, "");
    let worker = r.worker("t1").unwrap();
    r.runs(&worker, &["bench"]);
    let answer = r.sends(&worker, &["wait", "c1"]);
    // Whoever waits is not silent.
    r.pass(100);
    assert!(!answer.exists() && r.keeper().is_none());

    fs::write(&go, "").unwrap();
    let (end, line) = r.ended("c1");
    assert_eq!((&*end, &*line), ("failed, exit code 3", "no such tool"));
    let reply: Reply = serde_json::from_slice(&fs::read(&answer).unwrap()).unwrap();
    assert!(reply.ok);
    let printed = "\nit printed:\nso far\nits errors:\nno such tool";
    assert!(reply.text.ends_with(printed), "{}", reply.text);
    // One that has ended is answered at once.
    assert_eq!(r.asks(&worker, &["wait", "c1"]), reply.text);
    r.pass(10);
    assert!(r.keeper().is_none());
}

#[test]
fn the_keeper_hears_of_a_call_that_outlives_its_worker() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    // It works in the folder of the worker: also there it is not a leftover.
    let run = once(&go, "echo late").replacen("\n", "\ncd \"$1\" && touch \"$HX_CALL/on\"\n", 1);
    r.instrument(&keeper, "bench", &[("run", &run)]);
    r.asks(&keeper, &["task", "First."]);
    r.end(&keeper, "");
    let worker = r.worker("t1").unwrap();
    let project = r.folder(&worker).join("project");
    r.runs(&worker, &["bench", project.to_str().unwrap()]);
    r.until("it runs", |r| r.call_dir("c1").join("on").exists());
    r.end(&worker, "Done.");
    r.tick();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some("t1 ended"));
    r.end_keeper();
    assert!(r.keeper().is_none() && r.call("c1").end.is_none());
    fs::write(&go, "").unwrap();
    r.until("the keeper hears of it", |r| r.keeper().is_some());
    let why = "c1 (bench) ended: late";
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(why));
}

#[test]
fn a_wake_that_is_said_right_before_the_exit_arrives() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    // It ends as soon as its request is there, and nobody waits for the answer.
    let run = "#!/bin/sh\nask wake \"$1\" &\n\
               while kill -0 $! && ! ls \"$HX_CALL/.hx/outbox\" | grep -q json; do :; done\nexit 3\n";
    r.instrument(&keeper, "queue", &[("run", run)]);
    r.runs(&keeper, &["queue", "a place\n is free"]);
    assert_eq!(r.ended("c1").0, "failed, exit code 3");
    r.end(&keeper, "");
    let why = r.keeper().unwrap().why.unwrap();
    let both = "c1 (queue) says: a place is free; c1 (queue) failed, exit code 3";
    assert!(why.starts_with(both), "{why}");

    // A long one is cut, and the program can do nothing else.
    let keeper = r.keeper().unwrap();
    let run = "#!/bin/sh\nask wake \"$1\"\nask say Hello.\nask look c2 | head -1\n";
    r.instrument(&keeper, "queue", &[("run", run)]);
    r.runs(&keeper, &["queue", &"long ".repeat(100)]);
    r.ended("c2");
    let printed = fs::read_to_string(r.call_dir("c2").join(".hx/out")).unwrap();
    let said = "a program has look and wake\nc2, queue, o2, by the keeper\n";
    assert_eq!(printed, said);
    let last = wakes(r.l()).unwrap().pop().unwrap();
    assert_eq!((last.id.as_str(), last.text.len()), ("k2", 200));
}

#[test]
fn a_look_shows_the_last_calls_and_how_many_there_were_before() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", "#!/bin/sh\necho \"$1\"\n")]);
    for n in 1..=52 {
        let id = r.runs(&keeper, &["bench", &format!("it is {n}")]);
        assert_eq!(r.ended(&id).1, format!("it is {n}"));
    }
    for (line, last, before) in [
        (&["look"][..], 33, "\n  and 32 before"),
        (&["look", "bench"], 3, "\n  and 2 before"),
    ] {
        let look = r.asks(&keeper, line);
        let lines = (last..=52)
            .rev()
            .map(|n| format!("\n  c{n}  bench: it is {n}"));
        let lines: String = lines.collect();
        assert!(look.ends_with(&format!("{lines}{before}")), "{look}");
    }
}

#[test]
fn a_look_shows_the_last_tasks_and_what_their_workers_said() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let open = |r: &mut Rig| {
        let said = r.asks(
            &keeper,
            &["task", "Names: A is B.\nWrite it.", "--from", "t0"],
        );
        let id = said.split(' ').next().unwrap().to_string();
        r.until("it is at work", |r| r.worker(&id).is_some());
        r.worker(&id).unwrap()
    };
    // The first one ends last.
    let first = open(&mut r);
    for n in 2..=22 {
        let worker = open(&mut r);
        r.end(&worker, &format!("## Result\n\nIt is {n}."));
    }
    let silent = open(&mut r);
    r.end_as(&silent, Played::default());
    r.end(&first, &format!("Done.\n{}", "word ".repeat(100)));
    let look = r.asks(&keeper, &["look"]);
    let (_, ended) = look.split_once("\nended\n").unwrap();
    let lines: Vec<&str> = ended.lines().collect();
    assert!(lines[0].starts_with("  t1  Done. word word "), "{ended}");
    assert!(
        lines[0].ends_with(" ...") && lines[0].len() < 220,
        "{ended}"
    );
    assert_eq!(
        lines[1],
        "  t23  said nothing; its task was: Names: A is B."
    );
    assert_eq!(lines[2], "  t22  ## Result It is 22.");
    assert_eq!((lines.len(), lines[20]), (21, "  and 3 before"), "{ended}");
    // Each of them is still there by its ID.
    let look = r.asks(&keeper, &["look", "t2"]);
    assert!(
        look.contains("its last words: ## Result\n\nIt is 2.\n"),
        "{look}"
    );
}

/// The end of the task and of every call counts as read after it.
#[test]
fn a_look_at_a_task_shows_all_that_its_worker_did() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", "#!/bin/sh\necho 5\n")]);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    r.instrument(&worker, "bench", &[]);
    let id = r.runs(&worker, &["--version", ".", "bench"]);
    r.ended(&id);
    // More than a look at the instrument shows.
    for _ in 0..51 {
        r.runs(&worker, &["bench"]);
    }
    r.ended("c52");
    r.until("all have ended", |r| {
        calls(r.l()).unwrap().iter().all(|c| c.end.is_some())
    });
    r.end(&worker, "Done.");
    let look = r.client(&keeper, &["look", "t1"], "");
    let look = String::from_utf8(look.stdout).unwrap();
    let start = "\nput bench in use as o2: It helps.\ncalls\n  c52  bench: 5\n";
    assert!(look.contains(start), "{look}");
    let end = "\n  c2  bench: 5\nversion t1.1, from t0\n  c1  bench: 5\n";
    assert!(look.contains(end), "{look}");
    r.end(&keeper, "");
    let why = format!("{NOTHING}; t1 put bench in use as o2");
    assert_eq!(r.keeper().unwrap().why, Some(why));
}

#[test]
fn what_a_call_leaves_running_is_ended() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let run = "#!/bin/sh\nsleep 300 &\necho $!\n";
    r.instrument(&keeper, "bench", &[("run", run)]);
    r.runs(&keeper, &["bench"]);
    let (end, left) = r.ended("c1");
    assert_eq!(end, "ended");
    assert!(!lives(left.parse().unwrap()));
}

/// Each of these takes a second to end, and nobody is answered meanwhile.
#[test]
fn many_calls_that_leave_something_stubborn_end_at_once() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    let run = once(
        &go,
        "sh -c 'trap \"\" TERM; touch \"$HX_CALL/on\"; while :; do sleep 1; done' &\n\
         while [ ! -e \"$HX_CALL/on\" ]; do sleep 0.02; done; echo $!",
    );
    r.instrument(&keeper, "bench", &[("run", &run)]);
    for _ in 0..12 {
        r.runs(&keeper, &["bench"]);
    }
    fs::write(&go, "").unwrap();
    let has_exited = |n: usize| r.call_dir(&format!("c{n}")).join(".hx/out");
    let left: Vec<u32> = (1..=12).map(|n| number_in(&has_exited(n))).collect();
    std::thread::sleep(StdDuration::from_millis(300));
    let begun = Instant::now();
    r.tick();
    assert!(calls(r.l()).unwrap().iter().all(|c| c.end.is_some()));
    assert!(begun.elapsed() < StdDuration::from_secs(6));
    assert!(!left.into_iter().any(lives));
}

#[test]
fn a_program_that_fails_says_why() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(
        &keeper,
        "bench",
        &[("run", "#!/bin/sh\necho so far\nkill -9 $$\n")],
    );
    r.runs(&keeper, &["bench"]);
    let end = ("failed, signal 9".to_string(), "so far".to_string());
    assert_eq!(r.ended("c1"), end);
    // No interpreter.
    r.instrument(&keeper, "bench", &[("run", "#!/no/such/shell\n")]);
    let said = r.is_refused(&keeper, &["run", "bench"]);
    let why = "failed, it could not be started: ";
    assert!(said.starts_with(&format!("c2 {why}")), "{said}");
    assert!(r.ended("c2").0.starts_with(why));
    // Only the end of a long text is shown.
    let long = "#!/bin/sh\nyes 'a line' | head -c 70000000\necho last\n";
    r.instrument(&keeper, "bench", &[("run", long)]);
    r.runs(&keeper, &["bench"]);
    assert_eq!(r.ended("c3").1, "last");
    let look = r.asks(&keeper, &["look", "c3"]);
    assert!(look.ends_with("a line\nlast") && look.len() < 5000);
}

#[test]
fn an_instrument_can_be_a_text() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let draft = r.draft("sound");
    write(&draft, "poem.txt", "It must sound like rain.\n");
    // A link is a link in the copy too, wherever it leads.
    std::os::unix::fs::symlink("/etc/hosts", draft.join("link")).unwrap();
    let line = ["instrument", "sound", "How it should sound."];
    assert_eq!(r.asks(&keeper, &line), "o1 is in use");
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    assert!(r.prompt(&worker).contains("How it should sound."));
    let files = r.home.join("instruments/o1");
    assert!(files.join("poem.txt").is_file());
    let link = fs::read_link(files.join("link")).unwrap();
    assert_eq!(link, Path::new("/etc/hosts"));
    // A program that nobody may start is said at once.
    write(&draft, "run", "#!/bin/sh\n");
    let said = r.asks(&keeper, &line);
    let but = "o2 is in use, but its run is no program that can start";
    assert_eq!(said, but);
}

#[test]
fn a_call_without_an_end_is_ended_by_a_word() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", LONG)]);
    r.runs(&keeper, &["bench"]);
    let begun = r.data("bench").join("begun");
    r.until("it runs", |_| begun.exists());
    let group = r.call_group("c1");
    let said = r.asks(&keeper, &["stop", "c1", "it never ends"]);
    assert_eq!(said, "c1 is stopped");
    assert!(!is_process_group_alive(group));
    assert_eq!(r.ended("c1").0, "stopped: it never ends");
    let again = r.is_refused(&keeper, &["stop", "c1", "again"]);
    assert_eq!(again, "c1 has already ended");
    // Whoever stopped it knows.
    r.end(&keeper, "");
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
}

/// What hx starts reaches the keeper's folder, the project and the records.
#[test]
fn an_instrument_has_full_access() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    write(&r.folder(&keeper), "notes.md", "my notes\n");
    let run = format!(
        "#!/bin/sh\ntest -r '{}/ledger/events.jsonl' && echo made > '{}/made' && cat '{}/notes.md'\n",
        r.home.display(),
        r.top().join("shop").display(),
        r.folder(&keeper).display(),
    );
    r.instrument(&keeper, "bench", &[("run", &run)]);
    r.runs(&keeper, &["bench"]);
    assert_eq!(r.ended("c1").1, "my notes");
    assert!(r.top().join("shop/made").is_file());
}

#[test]
fn a_worker_without_instruments_does_not_hear_of_them() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", NUMBER)]);
    r.runs(&keeper, &["--version", "t0", "bench"]);
    assert_eq!(r.ended("c1").1, "4");
    r.asks(&keeper, &["task", "First.", "--no-instrument"]);
    let worker = r.worker("t1").unwrap();
    assert!(!r.prompt(&worker).contains("instrument"));
    for line in [
        &["run", "bench"][..],
        &["wait", "c1"],
        &["stop", "c1", "why"],
        &["instrument", "mine", "Mine."],
        &["instrument", "bench", "--drop", "why"],
    ] {
        let said = r.is_refused(&worker, line);
        assert_eq!(said, "that is for the keeper; you have look");
    }
    for id in ["o1", "c1", "bench"] {
        let said = r.is_refused(&worker, &["look", id]);
        assert_eq!(said, format!("there is no {id}"));
    }
    for line in [&["look"][..], &["look", "t0"]] {
        let look = r.asks(&worker, line);
        assert!(
            !look.contains("bench") && !look.contains("instrument"),
            "{look}"
        );
    }
}

#[test]
fn a_call_goes_on_with_the_set_it_began_with() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let go = r.top().join("go");
    let run = once(&go, "cat \"$(dirname \"$0\")/word\"");
    write(&r.draft("bench"), "word", "one\n");
    r.instrument(&keeper, "bench", &[("run", &run)]);
    r.runs(&keeper, &["bench"]);
    write(&r.draft("bench"), "word", "two\n");
    assert_eq!(r.instrument(&keeper, "bench", &[]), "o2");
    r.runs(&keeper, &["bench"]);
    let drop = ["instrument", "bench", "--drop", "It counted wrong."];
    assert_eq!(r.asks(&keeper, &drop), "bench is not in use any more");
    let why = "there is no instrument bench in use";
    assert_eq!(r.is_refused(&keeper, &["run", "bench"]), why);
    r.pass(3);
    for id in ["c1", "c2"] {
        assert!(r.call(id).end.is_none() && is_process_group_alive(r.call_group(id)));
    }
    fs::write(&go, "").unwrap();
    for (id, set, word) in [("c1", "o1", "one"), ("c2", "o2", "two")] {
        assert_eq!(r.ended(id), ("ended".to_string(), word.to_string()));
        assert_eq!(r.call(id).set, set);
    }

    // The history has every set, and the time without one.
    r.instrument(&keeper, "bench", &[]);
    let look = r.asks(&keeper, &["look", "bench"]);
    let lines: Vec<&str> = look.lines().map(str::trim).collect();
    let from = lines.iter().position(|l| *l == "history").unwrap();
    for (line, (start, end)) in lines[from + 1..].iter().zip([
        ("o4  put in use ", ": It helps."),
        ("o3  taken out of use ", ": It counted wrong."),
        ("o2  put in use ", ": It helps."),
        ("o1  put in use ", ": It helps."),
        ("calls", ""),
        ("c2  bench: ", "two"),
        ("c1  bench: ", "one"),
    ]) {
        assert!(line.starts_with(start) && line.ends_with(end), "{line}");
    }
    assert_eq!(lines.len(), from + 8, "{look}");
    let files = r.home.join("instruments/o4");
    assert!(look.contains(&format!("\nits files: {}\n", files.display())));
    let data = r.data("bench");
    assert!(look.contains(&format!("\nits data: {}\n", data.display())));
    let look = r.asks(&keeper, &["look", "o1"]);
    assert!(look.ends_with("/instruments/o1"), "{look}");
}

#[test]
fn after_a_crash_the_services_are_back_and_a_call_is_cut_off_and_told_once() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", LONG)]);
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    r.runs(&keeper, &["--version", "t0", "bench"]);
    assert_eq!(r.service_says("page", "hello"), "it is up");
    let begun = r.data("bench").join("begun");
    r.until("it runs", |_| begun.exists());
    let groups = [r.call_group("c1"), group_in(&r.service_dir("page"))];
    let port = r.port("page");

    r.start();
    assert!(!groups.iter().any(|g| is_process_group_alive(*g)));
    let end = ("cut off: hx broke off".to_string(), "half".to_string());
    assert_eq!(r.ended("c1"), end);
    assert!(!r.call_dir("c1").join(".hx/version").exists());
    assert_eq!(r.service_says("page", "hello"), "it is up");
    assert_eq!(r.port("page"), port);
    // This keeper is the first one: the goal is new to it, and the call is news as well.
    let why = r.keeper().unwrap().why.unwrap();
    let cut_off = "c1 (bench, t0) was cut off: hx broke off: half";
    assert!(why.contains(cut_off), "{why}");
    r.end_keeper();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
    r.pass(3);
    assert_eq!(fs::read_to_string(&begun).unwrap(), "begun\n");
    assert_eq!(calls(r.l()).unwrap().len(), 1);
}

#[test]
fn what_an_instrument_keeps_in_its_data_is_never_deleted() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let kept = r.data("bench").join("deep/kept");
    write(&r.data("bench"), "deep/kept", "mine\n");
    let has_it = |r: &Rig, when: &str| {
        let kept = fs::read_to_string(&kept).unwrap_or_default();
        assert_eq!(kept, "mine\n", "after {when}");
        for set in instruments(r.l()).unwrap() {
            let copy = r.home.join("instruments").join(set.id);
            assert!(!copy.join("data").exists(), "after {when}");
        }
    };
    let run = "#!/bin/sh\ncat \"$HX_DATA/deep/kept\"\n";
    let stop = "#!/bin/sh\necho stop >> stops\n";
    let programs = [("run", run), ("serve", SERVE), ("stop", stop)];
    let stops = r.data("bench").join("stops");
    let count = |n: usize| {
        let stops = stops.clone();
        move |_: &Rig| {
            fs::read_to_string(&stops)
                .unwrap_or_default()
                .lines()
                .count()
                == n
        }
    };
    r.instrument(&keeper, "bench", &programs);
    r.runs(&keeper, &["bench"]);
    assert_eq!(r.ended("c1").1, "mine");
    has_it(&r, "a call");
    r.instrument(&keeper, "bench", &programs);
    r.service_says("bench", "hello");
    has_it(&r, "a new set");
    r.asks(&keeper, &["instrument", "bench", "--drop", "why"]);
    r.until("it is dropped", count(1));
    r.pass(1);
    has_it(&r, "a drop");
    r.instrument(&keeper, "bench", &programs);
    r.service_says("bench", "hello");

    r.stop();
    r.until("it is stopped", Rig::is_over);
    assert!(count(2)(&r));
    has_it(&r, "a stop");
    r.goes_on();
    r.service_says("bench", "hello");
    has_it(&r, "going on");
    r.start();
    r.service_says("bench", "hello");
    has_it(&r, "a crash");
    r.owner(OwnerDecision::End).unwrap();
    r.until("it is over", Rig::is_over);
    assert!(count(3)(&r));
    has_it(&r, "the end of the goal");
}

#[test]
fn on_a_full_disk_nothing_is_started() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "bench", &[("run", NUMBER)]);
    r.disk.is_full.store(true, Ordering::SeqCst);
    let why = "less than 1 GB is left on the disk: nothing is started";
    assert_eq!(r.is_refused(&keeper, &["run", "bench"]), why);
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    r.pass(3);
    assert!(!r.service_dir("page").join("pid.json").exists());
    assert_eq!(calls(r.l()).unwrap(), []);
    r.disk.is_full.store(false, Ordering::SeqCst);
    assert_eq!(r.service_says("page", "hello"), "it is up");
}

// --- giving and ending ----------------------------------------------------------------------------

#[test]
fn a_version_is_given_and_the_goal_goes_on() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "First."]);
    r.asks(&keeper, &["task", "Second."]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/n", "5\n");
    r.end(&worker, "Done.");
    // The project has no git, so the version is a folder beside it. The other worker goes on.
    let beside = r.top().join("shop-make-it-better");
    assert_eq!(
        r.asks(&keeper, &["give", "t1", "It works."]),
        format!("t1.1 is in the folder {}", beside.display())
    );
    assert_eq!(fs::read_to_string(beside.join("n")).unwrap(), "5\n");
    assert!(r.worker("t2").is_some());
    let said = messages(r.l()).unwrap().pop().unwrap();
    assert_eq!((said.who, said.text.as_str()), (Who::Keeper, "It works."));
    assert_eq!(said.result.as_deref(), Some("t1.1"));
    assert_eq!((said.branch, said.folder), (None, Some(beside)));
    // Nothing of the owner has changed.
    assert_eq!(fs::read_to_string(r.top().join("shop/n")).unwrap(), "4\n");

    let worker = r.worker("t2").unwrap();
    r.asks(&keeper, &["stop", "t2", "not needed"]);
    assert!(!r.live().contains(&worker));
    r.end(&keeper, "");
    // It gave a version: nothing wakes it but the owner.
    r.pass(3);
    // t1 had ended in its own session, so there is one wake for that.
    if let Some(keeper) = r.keeper() {
        assert_eq!(keeper.why.as_deref(), Some("t1 ended"));
        r.asks(&keeper, &["give", "t1.1", "It works."]);
        r.end(&keeper, "");
    }
    r.pass(3);
    assert_eq!(r.live(), []);
    assert_eq!(load_charter(r.l(), GOAL).unwrap().0, CharterState::Active);

    // The owner has made it a repository meanwhile, and goes on with the same keeper.
    let shop = r.top().join("shop");
    let init = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&shop)
        .args(["init", "-q"])
        .status();
    assert!(init.unwrap().success());
    r.owner_says("Now make it blue.");
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some("the owner wrote"));
    assert_eq!(
        r.asks(&keeper, &["give", "t1.1", "Blue now."]),
        "t1.1 is on branch hx/make-it-better"
    );
    let said = messages(r.l()).unwrap().pop().unwrap();
    assert_eq!(said.branch.as_deref(), Some("hx/make-it-better"));
}

#[test]
fn only_the_owner_ends_a_goal() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Write it."]]);
    r.owner(OwnerDecision::End).unwrap();
    assert_eq!(load_charter(r.l(), GOAL).unwrap().0, CharterState::Ended);
    // Nobody works on, and the supervisor ends by itself.
    r.run(false);
    assert_eq!(r.live(), []);
    // The work is kept, and the copies of the project are gone.
    assert!(!r.work.join("t1").exists() && !r.work.join("keeper/project").exists());
    assert!(r.work.join("keeper/notes.md").exists());
    assert!(r.owner(OwnerDecision::End).is_err());
}

/// The notes and the instruments of one goal are there for the next one, and hx touches neither.
#[test]
fn the_keeper_of_a_new_goal_hears_what_an_earlier_one_left() {
    let mut first = Rig::new(&["claude-1", "claude-2"]);
    first.tick();
    let keeper = first.keeper().unwrap();
    let programs = [("run", NUMBER), ("serve", SERVE)];
    first.instrument(&keeper, "bench", &programs);
    let left = first.work.join("keeper");
    write(&left, "notes.md", "bench prints the number");
    first.owner(OwnerDecision::End).unwrap();
    first.run(false);

    let mut r = first.beside("shop");
    assert_eq!(r.work, first.work.with_file_name("2"));
    let told = format!("An earlier goal of this project left `{}`", left.display());
    r.tick();
    let keeper = r.keeper().unwrap();
    assert!(r.prompt(&keeper).contains(&told), "{}", r.prompt(&keeper));
    // Nothing is there, and nothing runs, before the keeper wants it.
    assert!(!r.draft("bench").exists() && !r.home.join("services").exists());
    assert_eq!(instruments(r.l()).unwrap(), []);
    fs::create_dir_all(r.draft("bench")).unwrap();
    fs::copy(left.join("instruments/bench/run"), r.draft("bench/run")).unwrap();
    r.asks(&keeper, &["instrument", "bench", "It prints the number."]);
    let call = r.runs(&keeper, &["--version", "t0", "bench"]);
    assert_eq!(r.ended(&call), ("ended".to_string(), "4".to_string()));
    assert_eq!(
        fs::read_to_string(left.join("notes.md")).unwrap(),
        "bench prints the number"
    );

    // One that is cut off may have noted nothing of it.
    write(&r.work, "keeper/notes.md", "I begin");
    r.end_as(&keeper, limit(r.clock.now() + Duration::hours(3)));
    let next = r.keeper().unwrap();
    assert!(r.prompt(&next).contains(&told));
    r.end(&next, "");
    let next = r.keeper().unwrap();
    assert!(!r.prompt(&next).contains("An earlier goal"));
    // At the start again the notes know nothing.
    r.owner_goes_back(GOAL, "Make it smaller.").unwrap();
    r.tick();
    assert!(r.prompt(&r.keeper().unwrap()).contains(&told));
}

/// The notes that are put back can be those of a keeper that was cut off and wrote nothing of it.
#[test]
fn an_earlier_goal_is_named_again_when_the_owner_goes_back() {
    let mut first = Rig::new(&["claude-1", "claude-2"]);
    first.tick();
    write(&first.work, "keeper/notes.md", "bench prints the number");
    first.owner(OwnerDecision::End).unwrap();
    first.run(false);

    let mut r = first.beside("shop");
    let names_it = |r: &Rig| {
        let prompt = r.prompt(&r.keeper().unwrap());
        prompt.contains("An earlier goal of this project left")
    };
    r.tick();
    write(&r.work, "keeper/notes.md", "I begin");
    let keeper = r.keeper().unwrap();
    r.end_as(&keeper, limit(r.clock.now() + Duration::hours(3)));
    r.owner_says("Which one?");
    let here = messages(r.l()).unwrap().pop().unwrap().id;
    write(&r.work, "keeper/notes.md", "the earlier goal has a bench");
    r.end_keeper();
    r.tick();
    assert!(!names_it(&r));
    r.owner_goes_back(&here, "This one.").unwrap();
    r.tick();
    let notes = fs::read_to_string(r.work.join("keeper/notes.md")).unwrap();
    assert_eq!(notes, "I begin");
    assert!(names_it(&r));
    r.end_keeper();
    r.owner_says("Go on.");
    r.tick();
    assert!(!names_it(&r));
}

#[test]
fn an_earlier_goal_that_left_nothing_is_not_named() {
    let mut first = Rig::new(&["claude-1"]);
    let says = |r: &mut Rig| {
        r.tick();
        let prompt = r.prompt(&r.keeper().unwrap());
        r.owner(OwnerDecision::End).unwrap();
        r.run(false);
        let told = prompt.split_once("An earlier goal of this project left `");
        told.map(|(_, rest)| PathBuf::from(rest.split('`').next().unwrap()))
    };
    assert_eq!(says(&mut first), None);
    let mut second = first.beside("shop");
    let empty = first.work.join("keeper");
    assert!(empty.join("notes.md").exists() && empty.join("instruments").exists());
    assert_eq!(says(&mut second), None);
    // The newest one with something in it, also when that is a text without notes.
    write(&empty, "instruments/how/README.md", "Look twice.");
    let mut third = first.beside("shop");
    // What is no folder of an earlier goal, or not one of this version.
    let beside = |name: &str| first.work.with_file_name(name);
    write(&beside("old"), "keeper/notes.md", "no number");
    write(&beside("9"), "keeper/notes.md", "a later one");
    fs::remove_dir_all(&second.work).unwrap();
    write(&second.work, "clone/n", "4");
    assert_eq!(says(&mut third), Some(empty));
    fs::remove_dir_all(&first.work).unwrap();
    assert_eq!(says(&mut first.beside("shop")), None);
}

#[test]
fn the_owners_decisions_wait_for_no_supervisor() {
    let mut r = Rig::new(&["claude-1"]);
    r.sup = None;
    let home = r.home.clone();
    let send = |decision: OwnerDecision| {
        let command = OwnerCommand::Decide { decision };
        send_owner_command(&home, command, StdDuration::ZERO).unwrap()
    };
    let say = |text: &str| {
        send(OwnerDecision::Say {
            text: text.into(),
            instead_of: None,
        })
    };
    assert!(say("Hello.").ok);
    assert!(!say("  ").ok);
    assert!(send(OwnerDecision::End).ok);
    assert!(!send(OwnerDecision::End).ok);
    let l = Ledger::open(&home).unwrap();
    let said = messages(&l).unwrap();
    assert_eq!(
        (said.len(), said[0].who, said[0].text.as_str()),
        (1, Who::Owner, "Hello.")
    );
}

// --- the notifications ---------------------------------------------------------------------------

const RESULT: &str = "hx: shop: There is a result.";
const ANSWER: &str = "hx: shop: The keeper needs an answer.";
const NO_KEEPER: &str = "hx: shop: The keeper cannot go on. Open hx to see why.";

#[test]
fn the_owner_is_called_for_an_answer_and_a_result_and_for_nothing_else() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["say", "I begin."]);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    r.end(&worker, "Done.");
    r.is_refused(&keeper, &["give", "t9", "It works."]);
    assert_eq!(r.shown(), [""; 0]);
    // Nobody's words are in it.
    r.asks(&keeper, &["say", "--needs-answer", "Red or blue?"]);
    assert_eq!(r.shown(), [ANSWER]);
    let said = messages(r.l()).unwrap().pop().unwrap();
    assert_eq!(said.text, "Red or blue?");
    r.pass(1);
    r.asks(&keeper, &["give", "t1", "It works."]);
    assert_eq!(r.shown(), [RESULT]);
    r.pass(5);
    assert_eq!(r.shown(), [""; 0]);
    // The keeper knows what each of the two does.
    let prompt = r.home.join("sessions").join(&keeper.id).join("prompt.md");
    let prompt = fs::read_to_string(prompt).unwrap();
    for ask in ["`./ask say \"...\"`", "`./ask give ID \"...\"`"] {
        let line = prompt.lines().find(|line| line.starts_with(ask)).unwrap();
        assert!(line.contains("with a notification"), "{line}");
    }
}

#[test]
fn several_calls_for_the_owner_become_one() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["give", "t0", "One."]);
    r.asks(&keeper, &["say", "--needs-answer", "Red or blue?"]);
    r.asks(&keeper, &["give", "t0", "Two."]);
    r.clock.advance_secs(59);
    r.tick();
    assert_eq!(r.shown(), [RESULT]);
    r.clock.advance_secs(1);
    r.tick();
    assert_eq!(r.shown(), [ANSWER]);
    // What waited is not said when the owner has looked, or has stopped the goal, meanwhile.
    r.asks(&keeper, &["give", "t0", "Three."]);
    note_look(&r.home);
    r.tick();
    end_look(&r.home);
    r.pass(3);
    r.asks(&keeper, &["give", "t0", "Four."]);
    r.asks(&keeper, &["give", "t0", "Five."]);
    r.stop();
    r.goes_on();
    r.pass(3);
    assert_eq!(r.shown(), [RESULT]);
}

#[test]
fn an_owner_who_looks_at_the_window_is_not_called() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    note_look(&r.home);
    r.asks(&keeper, &["give", "t0", "One."]);
    r.pass(2);
    assert_eq!(r.shown(), [""; 0]);
    // A window that broke leaves its sign, and that is soon too old.
    note_look(&r.home);
    let sign = fs::OpenOptions::new()
        .write(true)
        .open(r.home.join("looked-at"));
    let before = std::time::SystemTime::now() - StdDuration::from_secs(10);
    sign.unwrap().set_modified(before).unwrap();
    r.asks(&keeper, &["give", "t0", "Two."]);
    assert_eq!(r.shown(), [RESULT]);
}

#[test]
fn the_switch_of_the_notifications_counts_at_once() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    turn(&r.root(), false).unwrap();
    r.asks(&keeper, &["give", "t0", "One."]);
    turn(&r.root(), true).unwrap();
    r.pass(2);
    assert_eq!(r.shown(), [""; 0], "not later either");
    r.asks(&keeper, &["give", "t0", "Two."]);
    assert_eq!(r.shown(), [RESULT]);
}

#[test]
fn the_owner_is_called_once_when_nobody_can_be_the_keeper() {
    let mut r = Rig::new(&["claude-1"]);
    let use_up = |r: &mut Rig| {
        let until = r.clock.now() + Duration::hours(9);
        r.end_as(&r.keeper().unwrap(), limit(until));
        until
    };
    r.tick();
    let mut until = use_up(&mut r);
    for _ in 0..2 {
        // The computer sleeps: nobody was missed then.
        for _ in 0..3 {
            r.clock.advance_hours(1);
            r.tick();
        }
        r.pass(14);
        assert_eq!(r.shown(), [""; 0]);
        r.pass(1);
        assert_eq!(r.shown(), [NO_KEEPER]);
        r.pass(60);
        assert_eq!(r.shown(), [""; 0]);
        // Once there was a keeper it is said again.
        r.clock.set(until);
        r.tick();
        r.pass(1);
        until = use_up(&mut r);
    }
}

#[test]
fn what_was_missed_before_nobody_was_needed_does_not_count() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    // Each time the owner stops the keeper before it has done anything, and writes hours later.
    for has_heard in [false, true] {
        let until = r.clock.now() + Duration::hours(1);
        r.end_as(&r.keeper().unwrap(), limit(until));
        r.pass(14);
        assert_eq!(r.shown(), [""; 0]);
        if has_heard {
            r.pass(1);
            assert_eq!(r.shown(), [NO_KEEPER]);
        }
        r.clock.set(until);
        r.tick();
        let now = r.clock.now();
        r.sup().interrupt_keeper(now).unwrap();
        r.pass(120);
        assert_eq!(r.shown(), [""; 0], "it waits for the owner");
        r.owner_says("Go on.");
        r.tick();
    }
    let until = r.clock.now() + Duration::hours(1);
    r.end_as(&r.keeper().unwrap(), limit(until));
    r.pass(15);
    assert_eq!(r.shown(), [NO_KEEPER]);
}

#[test]
fn a_keeper_that_fails_once_calls_nobody_and_one_that_fails_each_time_does() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    r.end_as(&r.keeper().unwrap(), broken());
    // After its rest it is there again, and at work.
    r.pass(20);
    assert!(r.keeper().is_some());
    // Now it starts each time, and fails at once.
    let fails = |r: &mut Rig, minutes| {
        for _ in 0..minutes {
            if let Some(keeper) = r.keeper() {
                r.end_as(&keeper, broken());
            }
            r.pass(1);
        }
    };
    fails(&mut r, 14);
    assert_eq!(r.shown(), [""; 0]);
    fails(&mut r, 30);
    assert_eq!(r.shown(), [NO_KEEPER]);
}

/// Its vendor cannot be reached the whole night.
#[test]
fn the_owner_is_called_when_every_keeper_only_retries() {
    for fails in [false, true] {
        let mut r = Rig::new(&["claude-1"]);
        r.tick();
        let mut told = Vec::new();
        for n in 0..300 {
            // It fails after two minutes, or is ended as silent after two hours.
            if let Some(keeper) = r.keeper() {
                r.prints(&keeper, &retries(n));
                r.pass(1);
                r.prints(&keeper, &retries(n));
                r.pass(1);
                if fails {
                    r.end_as(&keeper, broken());
                }
            }
            r.pass(1);
            told.extend(r.shown().into_iter().map(|said| (n, said)));
        }
        assert!(r.sessions().len() > 2);
        let [(n, said)] = &told[..] else {
            panic!("{told:?}");
        };
        assert_eq!(said, NO_KEEPER);
        assert!(*n < 20, "{n}");
    }
    // One that got through after a few tries, and thinks for long, is at work.
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    for n in 0..5 {
        r.prints(&keeper, &retries(n));
        r.pass(1);
    }
    r.pass(60);
    assert_eq!(r.shown(), [""; 0]);
}

/// Only the owner can bring this keeper back. The computer sleeps once they were told, and not before: its
/// tool may only have been out of reach, and is asked again meanwhile.
#[test]
fn the_computer_stays_awake_until_the_owner_was_told_that_nobody_is_the_keeper() {
    for asked_for_a_time in [false, true] {
        let mut r = Rig::new(&["claude-1", "codex-1"]);
        *r.tools.choice.lock().unwrap() = Some(KeeperChoice {
            who: Some("claude-1".to_string()),
            at: r.clock.now(),
        });
        r.tick();
        let keeper = r.keeper().unwrap();
        if asked_for_a_time {
            r.asks(&keeper, &["wait", "30m"]);
            r.end(&keeper, "");
            r.tools.accounts.lock().unwrap()[0].signed_in = false;
            r.pass(29);
        } else {
            r.end_as(&keeper, signed_out());
        }
        r.pass(14);
        assert!(r.keeper().is_none() && r.sup().keeps_awake());
        r.pass(3);
        assert_eq!(r.shown(), [NO_KEEPER]);
        assert!(!r.sup().keeps_awake());
        r.pass(60);
        assert!(!r.sup().keeps_awake());
        // It was only out of reach.
        r.tools.back.lock().unwrap().push("claude-1".to_string());
        r.pass(11);
        assert!(r.keeper().is_some() && r.sup().keeps_awake());
    }
}

// --- the accounts ---------------------------------------------------------------------------------

/// Usage beyond the plan is on for claude-1, and its tool says how much of the 5 hours is used.
fn paid_rig(used: f64) -> Rig {
    let r = Rig::new(&["claude-1", "claude-2"]);
    r.tools.paid.lock().unwrap().push("claude-1".to_string());
    r.uses(used);
    r
}

impl Rig {
    fn uses(&self, used: f64) {
        let mut all = self.tools.used.lock().unwrap();
        all.insert("claude-1".to_string(), used);
    }

    fn limits(&self) -> Limits {
        self.tools.all().unwrap()[0].limits.clone()
    }

    /// Waits for the reading that is due while the account is at work.
    fn reads(&mut self) {
        let count = |r: &Self| r.tools.reads.count.load(Ordering::SeqCst);
        let before = count(self);
        self.tick();
        self.until("it is read", |r| count(r) > before);
    }
}

#[test]
fn an_account_with_paid_usage_works_inside_its_plan() {
    let mut r = paid_rig(0.5);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.account, "claude-1");
    r.asks(&keeper, &["task", "First.", "--model", "claude-1"]);
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker).join("project"), "n", "5\n");
    let look = r.asks(&keeper, &["look"]);
    let says = "claude-1  50 % left of 5 hours; paid usage is on: hx stops at 10 % left; 2 at work";
    assert!(look.contains(says), "{look}");

    // Its limits are read again every two minutes, and hx goes on while its tool thinks.
    let reads = r.tools.reads.clone();
    let slow = reads.is_slow.lock().unwrap();
    let before = reads.count.load(Ordering::SeqCst);
    r.uses(0.9);
    r.clock.advance_mins(2);
    r.tick();
    assert!(r.asks(&keeper, &["say", "I go on."]).starts_with("said"));
    r.pass(3);
    assert_eq!(r.live().len(), 2);
    drop(slow);
    r.until("both have ended", |r| r.worker("t1").is_none());
    // Two readings in all that time, and one before the next keeper started elsewhere.
    r.until("both are answered", |r| {
        r.tools.reads.count.load(Ordering::SeqCst) == before + 3
    });

    // The work is kept, and another account goes on.
    let ended = r.sessions();
    for session in &ended[..2] {
        assert_eq!(session.end, Some(SessionEnd::Limit));
        assert_eq!(session.words.as_deref(), Some(STOPPED_EARLY));
    }
    assert_eq!(r.version("t1.1").task, "t1");
    assert_eq!(r.task("t1").state, TaskState::Open);
    assert!(r.limits().closed.is_empty());
    r.until("another one is the keeper", |r| r.keeper().is_some());
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.account, "claude-2");
    let look = r.asks(&keeper, &["look"]);
    let closed = format!(": {STOPPED_EARLY}\n");
    assert!(look.contains("claude-1  closed until ") && look.contains(&closed));
    // It comes back by itself: nobody is called to repair it.
    let said = r.asks(
        &keeper,
        &["task", "More.", "--from", "t0", "--model", "claude-1"],
    );
    assert!(said.ends_with(&format!(" ({STOPPED_EARLY})")), "{said}");
    r.end(&keeper, "");
    r.pass(3);
    assert_eq!(r.live(), []);
    r.uses(0.1);
    r.pass(11);
    assert_eq!(r.worker("t1").unwrap().account, "claude-1");
}

/// The first start asks the tool, and nothing has failed when the plan is as good as used up.
#[test]
fn an_account_at_the_end_of_its_plan_starts_nothing() {
    for used in [Some(0.93), None] {
        let mut r = paid_rig(0.93);
        if used.is_none() {
            r.tools.used.lock().unwrap().clear();
        }
        r.tick();
        assert_eq!(r.live(), []);
        r.tick();
        let keeper = r.keeper().unwrap();
        assert_eq!((&*keeper.id, &*keeper.account), ("w1", "claude-2"));
        let why = used.map_or(NO_NUMBER, |_| STOPPED_EARLY);
        assert!(r.asks(&keeper, &["look"]).contains(why));
        // When the owner switches it off, the plan is used to its end.
        r.tools.paid.lock().unwrap().clear();
        r.pass(11);
        r.asks(&keeper, &["task", "First."]);
        assert_eq!(r.worker("t1").unwrap().account, "claude-1");
    }
}

#[test]
fn without_a_reading_for_ten_minutes_nothing_runs_on_paid_usage() {
    let mut r = paid_rig(0.5);
    r.tick();
    assert_eq!(r.keeper().unwrap().account, "claude-1");
    r.tools.reads.fail.store(true, Ordering::SeqCst);
    for _ in 0..4 {
        r.clock.advance_mins(2);
        r.reads();
    }
    assert_eq!(r.keeper().unwrap().id, "w1", "the last number is still new");
    r.clock.advance_mins(2);
    r.reads();
    r.until("it has ended", |r| r.sessions()[0].end.is_some());
    let first = &r.sessions()[0];
    assert_eq!(first.end, Some(SessionEnd::Limit));
    assert_eq!(first.words.as_deref(), Some(NO_NUMBER));
    r.until("another one is the keeper", |r| r.keeper().is_some());
    assert_eq!(r.keeper().unwrap().account, "claude-2");
    // An account without paid usage is not asked again and again: its start had no answer either.
    r.reads();
    let count = r.tools.reads.count.load(Ordering::SeqCst);
    r.pass(8);
    assert_eq!(r.tools.reads.count.load(Ordering::SeqCst), count);
}

/// Another account can have the number since, and nothing is known of its paid usage yet.
#[test]
fn an_account_that_has_the_number_of_another_is_asked_at_once() {
    let mut r = Rig::new(&["claude-1"]);
    r.tools.reads.fail.store(true, Ordering::SeqCst);
    r.tick();
    r.reads();
    let count = |r: &Rig| r.tools.reads.count.load(Ordering::SeqCst);
    let before = count(&r);
    r.pass(2);
    assert_eq!(count(&r), before, "not again for ten minutes");
    r.tools.accounts.lock().unwrap()[0].signed_in_at = Some(r.clock.now());
    r.reads();
}

/// The first answer about a new account counts, also in a pass that began before the owner signed in.
#[test]
fn a_new_account_whose_plan_is_used_up_is_not_started_on() {
    let mut r = Rig::new(&["claude-1"]);
    r.tools.paid.lock().unwrap().push("claude-1".to_string());
    r.uses(1.0);
    let signed_in_at = r.clock.now() + TimeDelta::seconds(2);
    r.tools.accounts.lock().unwrap()[0].signed_in_at = Some(signed_in_at);
    r.tick();
    assert_eq!(r.live(), []);
    assert!(r.tools.accounts().unwrap()[0].limits.is_paid);
}

/// What was asked about the one before says nothing about it.
#[test]
fn nothing_starts_on_another_account_that_got_the_number_meanwhile() {
    let mut r = Rig::new(&["claude-1"]);
    r.tools.paid.lock().unwrap().push("claude-1".to_string());
    r.uses(0.5);
    r.tools.is_swapped_at_start.store(true, Ordering::SeqCst);
    r.tick();
    assert_eq!(r.sessions(), []);
    assert_eq!(r.tools.accounts().unwrap()[0].limits.read_at, None);
    r.tick();
    assert_eq!(r.live().len(), 1);
    assert!(r.tools.accounts().unwrap()[0].limits.is_paid);
}

/// The owner may speak of "Claude work", and a task takes the id.
#[test]
fn the_keeper_reads_what_the_owner_calls_an_account() {
    let mut r = Rig::new(&["claude-1", "claude-2", "codex-1"]);
    {
        let mut all = r.tools.accounts.lock().unwrap();
        all[1].name = Some("work".to_string());
        // The owner has taken this one away.
        all[2].name = Some(String::new());
    }
    r.tick();
    let keeper = r.keeper().unwrap();
    let prompt = r.prompt(&keeper);
    let look = r.asks(&keeper, &["look"]);
    for said in [prompt, look] {
        assert!(
            said.contains("\n  claude-2 \"Claude work\"  not known"),
            "{said}"
        );
        assert!(said.contains("\n  claude-1  not known"), "{said}");
        assert!(said.contains("\n  codex-1  not known"), "{said}");
    }
    r.asks(&keeper, &["task", "First.", "--model", "claude-2"]);
    assert_eq!(r.worker("t1").unwrap().account, "claude-2");
    r.tools.accounts.lock().unwrap()[1].signed_in = false;
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains("claude-2 \"Claude work\"  signed out"),
        "{look}"
    );
}

/// The record is shared: what one engine has read ends the sessions of all. So it does on an account
/// that is off and lets its agents finish.
#[test]
fn what_one_goal_reads_of_paid_usage_counts_for_every_goal() {
    let mut r = paid_rig(0.5);
    r.tick();
    let mut other = r.beside("garden");
    // The other account is as busy.
    r.tools.accounts.lock().unwrap()[1].signed_in = false;
    other.tick();
    assert_eq!(other.keeper().unwrap().account, "claude-1");
    r.tools.accounts.lock().unwrap()[0].selected = false;
    r.uses(0.95);
    r.clock.advance_mins(2);
    r.until("it is read", |r| r.keeper().is_none());
    assert!(other.keeper().is_some());
    other.tick();
    assert_eq!(other.sessions()[0].end, Some(SessionEnd::Limit));
}

/// What Claude says in its stream when paid usage is on and 9 % are left, with other fields.
fn limit_line(changes: Value) -> String {
    let mut info = json!({"status": "allowed_warning", "rateLimitType": "five_hour",
        "utilization": 0.91, "overageStatus": "allowed", "isUsingOverage": false,
        "overageEnabled": true});
    let fields = info.as_object_mut().unwrap();
    fields.extend(changes.as_object().unwrap().clone());
    let line = json!({"type": "rate_limit_event", "rate_limit_info": info});
    format!("{line}\n")
}

/// `paid_rig`, where nobody else can go on. Its keeper runs.
fn alone_on_paid_usage(used: f64) -> Rig {
    let mut r = paid_rig(used);
    r.tools.accounts.lock().unwrap()[1].signed_in = false;
    r.tick();
    assert_eq!(r.keeper().unwrap().account, "claude-1");
    r
}

/// The whole stream is read again when a session ends, and what it said an hour ago is no news.
#[test]
fn an_old_line_does_not_take_the_place_of_a_newer_reading() {
    for fails in [false, true] {
        let mut r = alone_on_paid_usage(0.5);
        let keeper = r.keeper().unwrap();
        let resets_at = (r.clock.now() + Duration::hours(4)).timestamp();
        let said = json!({"utilization": 0.76, "resetsAt": resets_at});
        r.prints(&keeper, &limit_line(said));
        r.tick();
        assert_eq!(r.limits().windows[FIVE_HOURS].used, 0.76);
        r.uses(0.93);
        r.tools.reads.fail.store(fails, Ordering::SeqCst);
        r.pass(if fails { 11 } else { 2 });
        r.until("it has ended", |r| r.keeper().is_none());
        r.pass(3);
        assert_eq!(r.live(), []);
        let used = r.limits().windows.get(FIVE_HOURS).map(|w| w.used);
        assert_eq!(used, (!fails).then_some(0.93));
    }
}

#[test]
fn a_reading_that_began_before_a_line_does_not_open_the_account_again() {
    let mut r = alone_on_paid_usage(0.5);
    let keeper = r.keeper().unwrap();
    let reads = r.tools.reads.clone();
    let before = reads.count.load(Ordering::SeqCst);
    let slow = reads.is_slow.lock().unwrap();
    r.uses(0.89);
    r.clock.advance_mins(2);
    r.tick();
    r.clock.advance_secs(5);
    r.prints(&keeper, &limit_line(json!({})));
    r.tick();
    assert_eq!(r.live(), []);
    drop(slow);
    r.until("it is read", |r| {
        r.tools.reads.count.load(Ordering::SeqCst) > before
    });
    for _ in 0..20 {
        std::thread::sleep(StdDuration::from_millis(10));
        r.tick();
    }
    assert_eq!(r.live(), []);
    assert_eq!(r.limits().windows[FIVE_HOURS].used, 0.91);
}

/// A number gets old whatever its next reading does, and whatever happens to the date.
#[test]
fn a_reading_that_hangs_or_a_wrong_clock_lets_nothing_run_on() {
    let mut r = alone_on_paid_usage(0.5);
    let reads = r.tools.reads.clone();
    let slow = reads.is_slow.lock().unwrap();
    r.pass(9);
    assert_eq!(r.live().len(), 1, "the last number is still new");
    r.pass(2);
    assert_eq!(r.sessions()[0].words.as_deref(), Some(NO_NUMBER));
    drop(slow);
    drop(r);

    let mut r = alone_on_paid_usage(0.5);
    r.clock.set_back(Duration::hours(3));
    r.uses(1.0);
    r.pass(3);
    r.until("it is read", |r| r.keeper().is_none());
    assert_eq!(r.sessions()[0].words.as_deref(), Some(STOPPED_EARLY));
}

/// The network needs a moment, and one question without an answer means nothing then.
#[test]
fn after_a_sleep_a_second_reading_is_waited_for() {
    for comes_back in [true, false] {
        let mut r = alone_on_paid_usage(0.5);
        r.tools.reads.fail.store(true, Ordering::SeqCst);
        r.clock.advance_mins(60);
        r.reads();
        r.pass(1);
        assert_eq!(r.live().len(), 1);
        r.tools.reads.fail.store(!comes_back, Ordering::SeqCst);
        r.clock.advance_mins(1);
        r.reads();
        r.until("it is noted", |r| {
            !comes_back || r.limits().read_at == Some(r.clock.now())
        });
        r.pass(1);
        assert_eq!(r.live().len(), usize::from(comes_back));
    }
}

/// Somebody can add credits while a session runs, and Codex says nothing about it in its stream.
#[test]
fn paid_usage_that_is_switched_on_meanwhile_is_seen() {
    let mut r = Rig::new(&["codex-1"]);
    let uses = |r: &Rig, used| {
        let mut all = r.tools.used.lock().unwrap();
        all.insert("codex-1".to_string(), used);
    };
    uses(&r, 0.5);
    r.tick();
    assert!(r.keeper().is_some());
    r.tools.paid.lock().unwrap().push("codex-1".to_string());
    uses(&r, 1.0);
    r.pass(10);
    r.until("it has ended", |r| r.keeper().is_none());
    assert_eq!(r.sessions()[0].words.as_deref(), Some(STOPPED_EARLY));
}

/// One of them says it first, and the others are billed as well: also those of another goal.
#[test]
fn one_that_is_billed_ends_the_others_with_its_model() {
    let mut r = alone_on_paid_usage(0.5);
    let keeper = r.keeper().unwrap();
    for model in ["claude/big", "claude/big", "claude/old"] {
        r.asks(&keeper, &["task", "It.", "--from", "t0", "--model", model]);
        r.tick();
    }
    let [first, second, third] = ["t1", "t2", "t3"].map(|t| r.worker(t).unwrap());
    let mut other = r.beside("garden");
    other.tick();
    let theirs = other.keeper().unwrap();
    other.asks(&theirs, &["task", "It.", "--model", "claude/big"]);
    assert!(other.worker("t1").is_some());

    // The plan is used up, which nobody has read.
    r.uses(1.0);
    let billed = json!({"isUsingOverage": true, "status": "allowed", "utilization": null});
    r.prints(&first, &limit_line(billed));
    r.tick();
    for ended in [&first, &second] {
        let all = r.sessions();
        let ended = all.iter().find(|s| s.id == ended.id).unwrap();
        assert_eq!(ended.words.as_deref(), Some(BILLED));
    }
    other.tick();
    assert!(other.worker("t1").is_none());
    // The tool is asked at once, and not only two minutes after the last time.
    r.until("the rest ends", |r| r.live().is_empty());
    let all = r.sessions();
    let third = all.iter().find(|s| s.id == third.id).unwrap();
    assert_eq!(third.words.as_deref(), Some(STOPPED_EARLY));
    assert_eq!(all.len(), 4, "nothing started meanwhile");
}

#[test]
fn the_sessions_of_an_account_stop_at_the_same_time() {
    let mut r = alone_on_paid_usage(0.5);
    let keeper = r.keeper().unwrap();
    for _ in 0..4 {
        let line = ["task", "It.", "--from", "t0", "--model", "claude/slow"];
        r.asks(&keeper, &line);
        r.tick();
    }
    assert_eq!(r.live().len(), 5);
    let mut all = r.tools.accounts.lock().unwrap();
    let limits = &mut all[0].limits;
    limits.windows.get_mut(FIVE_HOURS).unwrap().used = 0.95;
    drop(all);
    std::thread::sleep(StdDuration::from_millis(200));
    let start = Instant::now();
    r.tick();
    assert_eq!(r.live(), []);
    // Each takes 0.7 seconds and more.
    assert!(start.elapsed() < StdDuration::from_millis(2500));
}

/// A tool may never give a number: the keeper hears of the task then, and chooses another account.
#[test]
fn the_keeper_hears_of_a_task_whose_account_says_no_number() {
    let mut r = paid_rig(0.5);
    r.tools.used.lock().unwrap().clear();
    // The first start finds it out.
    r.tick();
    r.open(&[&["First.", "--model", "claude-1"]]);
    r.pass(1);
    assert_eq!(r.task("t1").state, TaskState::Open);
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
}

/// The stream of a session is faster than a question to its tool.
#[test]
fn a_session_that_says_that_it_is_billed_ends_at_once() {
    let line = limit_line;
    let start = || {
        let mut r = Rig::new(&["claude-1"]);
        r.open(&[
            &["First.", "--model", "claude/big"],
            &["Second.", "--model", "claude/old"],
        ]);
        let both = ["t1", "t2"].map(|t| r.worker(t).unwrap());
        let resets_at = (r.clock.now() + Duration::minutes(90)).timestamp();
        (r, both, resets_at)
    };
    // The vendor refuses extra usage: the plan is used to its end.
    let (mut r, [first, _], resets_at) = start();
    let refused = json!({"overageStatus": "rejected", "resetsAt": resets_at});
    r.prints(&first, &line(refused));
    r.tick();
    assert_eq!(r.live().len(), 2);
    assert!(!r.limits().is_paid);
    // It would bill, which nobody knew: everything on that account ends.
    r.prints(&first, &line(json!({"resetsAt": resets_at})));
    r.tick();
    assert_eq!(r.live(), []);
    for task in ["t1", "t2"] {
        assert_eq!(r.ends(task), [("claude-1".to_string(), SessionEnd::Limit)]);
    }
    r.pass(80);
    assert_eq!(r.live(), []);
    r.pass(11);
    assert!(r.worker("t1").is_some());

    drop(r);

    // It is billed already: this one ends, and its model rests. The plan has room for the others.
    let (mut r, [first, second], resets_at) = start();
    let billed = json!({"isUsingOverage": true, "status": "allowed", "utilization": 0.2,
        "resetsAt": resets_at});
    r.prints(&first, &line(billed.clone()));
    r.tick();
    assert_eq!(r.live(), std::slice::from_ref(&second));
    assert_eq!(r.sessions()[1].words.as_deref(), Some(BILLED));
    let closed = r.limits().closed;
    assert_eq!(closed.keys().collect::<Vec<_>>(), ["big"]);
    assert_eq!(closed["big"].until.timestamp(), resets_at);

    // One that has ended by itself has done its work, and closes its model all the same.
    r.prints(&second, &line(billed));
    r.end(&second, "Done.");
    assert_eq!(r.task("t2").state, TaskState::Ended);
    assert_eq!(r.limits().closed["old"].why, BILLED);
}

/// The keeper reads of each limit what the owner sees in the window.
#[test]
fn a_look_says_how_much_of_each_limit_is_left() {
    let mut r = Rig::new(&["claude-1", "claude-2", "agy-1", "codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    {
        let mut all = r.tools.accounts.lock().unwrap();
        for account in all.iter_mut() {
            let window = |used| Window {
                used,
                resets_at: None,
            };
            if account.id == "agy-1" {
                account.limits.others = [(WEEK.to_string(), window(0.0))].into();
            }
            account.limits.windows = match account.id.as_str() {
                "agy-1" => [(FIVE_HOURS, 0.75), (WEEK, 0.3)]
                    .map(|(name, used)| (name.to_string(), window(used)))
                    .into(),
                "claude-2" => [(WEEK.to_string(), window(0.53))].into(),
                _ => Default::default(),
            };
            account.limits.no_five_hours = account.id == "claude-2";
            // As an hx from before noted it.
            account.limits.used = (account.id == "codex-1").then_some(0.5);
        }
    }
    let look = r.asks(&keeper, &["look"]);
    for line in [
        "agy-1  25 % left of 5 hours; 70 % left of the week\n  \
         agy-1 for models of other vendors  100 % left of the week\n",
        "codex-1  50 % left\n",
        "claude-1  not known how much is left; 1 at work\n",
        "claude-2  47 % left of the week; no 5-hour limit\n",
    ] {
        assert!(look.contains(line), "{look}");
    }
    // Those models may be open when the rest is used up.
    r.close_account("agy-1", "", r.clock.now() + Duration::hours(3));
    let look = r.asks(&keeper, &["look"]);
    let (_, agy) = look.split_once("\n  agy-1  closed until ").unwrap();
    let line = "\n  agy-1 for models of other vendors  100 % left of the week\n";
    assert!(agy.contains(line), "{look}");
}

/// The owner: with the same left, an account that resets in 24 hours is to be used twice as much as one
/// that resets in 48, and after its reset it is shared anew.
#[test]
fn the_keeper_sees_at_each_start_how_much_an_hour_each_account_has() {
    let mut r = Rig::new(&["claude-1", "claude-2", "codex-1"]);
    let has = |r: &Rig, id: &str, used, hours| {
        let resets_at = Some(r.clock.now() + Duration::hours(hours));
        let mut all = r.tools.accounts.lock().unwrap();
        let account = all.iter_mut().find(|a| a.id == id).unwrap();
        account.limits.read_at = Some(r.clock.now());
        account.limits.windows = [
            (WEEK.to_string(), Window { used, resets_at }),
            (FIVE_HOURS.to_string(), Window { used, resets_at }),
        ]
        .into();
    };
    has(&r, "claude-1", 0.4, 24);
    has(&r, "claude-2", 0.4, 48);
    r.tick();
    let keeper = r.keeper().unwrap();
    let prompt = r.prompt(&keeper);
    let of = |text: &str, id: &str| {
        let start = format!("  {id}  ");
        let line = text.lines().find(|l| l.starts_with(&start));
        line.unwrap_or_else(|| panic!("{id}: {text}")).to_string()
    };
    assert!(
        of(&prompt, "claude-1").contains(": 2.50 % an hour"),
        "{prompt}"
    );
    assert!(
        of(&prompt, "claude-2").contains(": 1.25 % an hour"),
        "{prompt}"
    );
    for id in ["claude-1", "claude-2"] {
        let line = of(&prompt, id);
        assert_eq!(line.matches("an hour").count(), 1, "only the week: {line}");
    }
    assert!(of(&prompt, "codex-1").ends_with("not known how much is left"));
    let look = r.asks(&keeper, &["look"]);
    assert!(
        of(&look, &keeper.account).ends_with("; 1 at work"),
        "{look}"
    );
    // After the reset it is full, with a week to go.
    has(&r, "claude-1", 0.0, 7 * 24);
    let look = r.asks(&keeper, &["look"]);
    assert!(of(&look, "claude-1").contains(": 0.60 % an hour"), "{look}");
    // hx does not use the last 10 % where more is billed: those are not to be shared out.
    has(&r, "claude-1", 0.88, 20);
    for (is_paid, rate) in [(false, ": 0.60 % an hour"), (true, ": 0.10 % an hour")] {
        r.tools.accounts.lock().unwrap()[0].limits.is_paid = is_paid;
        let look = r.asks(&keeper, &["look"]);
        assert!(of(&look, "claude-1").contains(rate), "{look}");
    }
    r.tools.accounts.lock().unwrap()[0].limits.is_paid = false;
    // Close to the reset it is no more than what is left.
    has(&r, "claude-1", 0.4, 0);
    let look = r.asks(&keeper, &["look"]);
    assert!(!look.contains("inf") && !look.contains("NaN"), "{look}");
}

/// The last reading is from the last start or end of a session: with long ones it is old.
#[test]
fn a_look_at_an_account_asks_how_much_is_left_now() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.tools.used.lock().unwrap().insert("claude-1".into(), 0.71);
    let look = r.asks(&keeper, &["look"]);
    assert!(look.contains("claude-1  not known how much is left; 1 at work\n"));
    let ask = |r: &mut Rig| {
        let answer = r.sends(&keeper, &["look", "claude-1"]);
        r.until("it has an answer", |_| answer.exists());
        let reply: Reply = serde_json::from_slice(&fs::read(answer).unwrap()).unwrap();
        reply.text
    };
    let left = "account\n  claude-1  29 % left of 5 hours; 1 at work\n";
    let has = "  it has the owner's instructions and skills, but not their connectors\n";
    let text = ask(&mut r);
    let expected = format!("{left}{has}models, ");
    assert!(text.starts_with(&expected), "{text}");
    // It is noted for everybody.
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains("claude-1  29 % left of 5 hours; 1 at work\n"),
        "{look}"
    );
    // The tool answers, but without a number.
    r.tools.used.lock().unwrap().clear();
    let text = ask(&mut r);
    let old = "  its tool did not say how much is left now: a number here is the last reading\n";
    let expected = format!("{left}{old}{has}models, ");
    assert!(text.starts_with(&expected), "{text}");
    // The sign-in of this computer lacks nothing.
    r.tools.accounts.lock().unwrap()[0].already_here = true;
    let text = ask(&mut r);
    let all = "\n  it has all that the owner set up here, their connectors too\nmodels, ";
    assert!(text.contains(all), "{text}");
}

// --- services -------------------------------------------------------------------------------------

/// Answers `look`, also with an ID, with what `ask look` says, `say` by trying to speak, else with `it is up`.
const SERVE: &str = r#"#!/usr/bin/perl
use IO::Socket::INET;
$| = 1;
my $all = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $ENV{PORT},
    Listen => 5, ReuseAddr => 1) or die "no port: $!";
print "it is up\n";
while (my $one = $all->accept) {
    my $line = <$one>;
    if ($line =~ /(look( [\w-]+)?)/) { print $one `ask $1`; }
    elsif ($line =~ /say/) { print $one `ask say Hello.`; }
    elsif ($line =~ /end/) { print $one "bye"; exit 0; }
    else { print $one "it is up"; }
    close $one;
}
"#;

#[test]
fn a_service_stays_at_its_address() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    r.instrument(&keeper, "queue", &[("serve", SERVE)]);
    let ports = ["page", "queue"].map(|name| r.port(name));
    assert_ne!(ports[0], ports[1]);
    let is_up = |r: &mut Rig| {
        assert_eq!(["page", "queue"].map(|name| r.port(name)), ports);
        for name in ["page", "queue"] {
            assert_eq!(r.service_says(name, "hello"), "it is up");
        }
    };
    is_up(&mut r);
    // It looks as the keeper does, and it can do nothing else but wake it.
    r.owner_says("Secret.");
    let look = r.service_says("page", "look");
    assert!(
        look.starts_with("accounts\n") && !look.contains("Secret."),
        "{look}"
    );
    let look = r.service_says("page", "look claude-1");
    assert!(
        look.contains("\n  big (Big 5): low, high\n") && !look.contains("Secret."),
        "{look}"
    );
    let said = r.service_says("page", "say");
    assert_eq!(said, "a program has look and wake\n");
    let look = r.asks(&keeper, &["look", "page"]);
    let runs = format!(
        "\nits serve, http://localhost:{}: running\nit is up\n",
        ports[0]
    );
    assert!(look.contains(&runs), "{look}");

    // A new set starts from its own files.
    let new = SERVE.replace("it is up", "it is new");
    r.instrument(&keeper, "page", &[("serve", &new)]);
    assert_eq!(r.service_says("page", "hello"), "it is new");
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    is_up(&mut r);
    r.asks(&keeper, &["instrument", "page", "--drop", "Later."]);
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    is_up(&mut r);

    // With a stop it goes offline, and it is back when the owner goes on.
    let groups = |r: &Rig| ["page", "queue"].map(|name| group_in(&r.service_dir(name)));
    let ran = groups(&r);
    r.stop();
    r.tick();
    assert!(r.is_over() && !ran.iter().any(|g| is_process_group_alive(*g)));
    // The number of one that has ended can be given to somebody else.
    for name in ["page", "queue"] {
        assert!(!r.service_dir(name).join("pid.json").exists());
    }
    r.goes_on();
    is_up(&mut r);
    // The engine is killed: the next one takes the address back.
    let ran = groups(&r);
    r.start();
    assert!(!ran.iter().any(|g| is_process_group_alive(*g)));
    is_up(&mut r);

    let ran = groups(&r);
    r.owner(OwnerDecision::End).unwrap();
    r.tick();
    assert!(r.is_over() && !ran.iter().any(|g| is_process_group_alive(*g)));
}

#[test]
fn a_service_that_ends_is_started_again_after_ten_seconds() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    assert_eq!(r.service_says("page", "end"), "bye");
    let ended = ": has ended\nit is up\n";
    let start = Instant::now();
    while !r.asks(&keeper, &["look", "page"]).contains(ended) {
        assert!(start.elapsed() < StdDuration::from_secs(30));
    }
    // One that ends well is not down.
    let trouble = r.service_dir("page").join("trouble");
    assert!(!trouble.exists());
    r.clock.advance_secs(11);
    assert_eq!(r.service_says("page", "hello"), "it is up");

    // One that ends at once does not come back at once.
    let broken = "#!/bin/sh\necho x >> starts\necho broken >&2\n\
                  while [ -e works ]; do sleep 0.02; done\nexit 1\n";
    r.instrument(&keeper, "page", &[("serve", broken)]);
    let starts = r.data("page").join("starts");
    let count = || {
        fs::read_to_string(&starts)
            .unwrap_or_default()
            .lines()
            .count()
    };
    r.until("it has started", |_| count() == 1);
    for _ in 0..20 {
        r.tick();
        std::thread::sleep(StdDuration::from_millis(10));
    }
    assert_eq!(count(), 1);
    let look = r.asks(&keeper, &["look", "page"]);
    assert!(look.contains(": has ended\nbroken\n"), "{look}");
    // The window hears of one that breaks, until it is taken out of use.
    let words = "The page failed, exit code 1. I start it again.";
    assert_eq!(fs::read_to_string(&trouble).unwrap(), words);
    assert!(look.contains(words), "{look}");
    // A start is no proof that it works, so the word does not come and go with each.
    fs::write(r.data("page").join("works"), "").unwrap();
    r.clock.advance_secs(11);
    r.until("it has started again", |_| count() == 2);
    assert_eq!(fs::read_to_string(&trouble).unwrap(), words);
    r.clock.advance_secs(11);
    r.pass(1);
    assert!(!trouble.exists());

    // One that is down is that no more once it is taken out of use.
    fs::remove_file(r.data("page").join("works")).unwrap();
    r.until("it is down again", |_| trouble.exists());
    r.asks(&keeper, &["instrument", "page", "--drop", "Enough."]);
    r.pass(2);
    assert_eq!(count(), 2);
    assert!(!trouble.exists());
}

#[test]
fn what_a_service_prints_wakes_nobody_and_ask_wake_does() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let serve = "#!/bin/sh\nwhile :; do\necho tick\n\
                 [ -e call ] && rm call && ask wake \"a place is free\"\nsleep 0.01\ndone\n";
    r.instrument(&keeper, "queue", &[("serve", serve)]);
    r.end(&keeper, "");
    // A service is no plan: the keeper is asked once whether that was all.
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
    r.end_keeper();
    let out = r.service_dir("queue").join("out");
    let printed = || fs::metadata(&out).map_or(0, |m| m.len());
    r.until("it prints", |_| printed() > 0);
    let before = printed();
    r.pass(200);
    r.until("it prints more", |_| printed() > before);
    assert_eq!(r.live(), []);

    fs::write(r.data("queue").join("call"), "").unwrap();
    r.until("the keeper is there", |r| r.keeper().is_some());
    let why = "queue says: a place is free";
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(why));
    r.end_keeper();
    assert_eq!(r.keeper().unwrap().why.as_deref(), Some(NOTHING));
    r.end_keeper();
    r.pass(5);
    assert_eq!(r.live(), [], "it is told once");
}

#[test]
fn a_taken_port_is_said_and_the_address_does_not_move() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    let port = r.port("page");
    r.service_says("page", "hello");
    r.asks(&keeper, &["instrument", "page", "--drop", "why"]);
    let other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    r.instrument(&keeper, "page", &[("serve", SERVE)]);
    r.tick();
    let trouble = r.service_dir("page").join("trouble");
    let words = format!("Another program uses the address of the page, http://localhost:{port}.");
    assert_eq!(fs::read_to_string(&trouble).unwrap(), words);
    assert!(r.asks(&keeper, &["look", "page"]).contains(&words));
    drop(other);
    r.clock.advance_mins(1);
    assert_eq!(r.service_says("page", "hello"), "it is up");
    assert!(!trouble.exists());
    assert_eq!(r.port("page"), port);
}

/// It says that it runs, and ends when `over` is there.
const STOP: &str = "#!/bin/sh\necho x >> stops\nwhile [ ! -e over ]; do sleep 0.02; done\n";

#[test]
fn a_stop_runs_every_stop_program_and_waits_for_it() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let serve = "#!/bin/sh\necho x >> starts\nexec sleep 300\n";
    // One that ends in time, one without a service, and one that hangs.
    r.instrument(&keeper, "rented", &[("serve", serve), ("stop", STOP)]);
    r.instrument(&keeper, "alone", &[("stop", STOP)]);
    r.instrument(&keeper, "stuck", &[("serve", serve), ("stop", STOP)]);
    r.instrument(&keeper, "bench", &[("run", LONG)]);
    r.runs(&keeper, &["bench"]);
    let count = |r: &Rig, name: &str, file: &str| {
        let text = fs::read_to_string(r.data(name).join(file));
        text.unwrap_or_default().lines().count()
    };
    r.until("both serve", |r| {
        ["rented", "stuck"]
            .iter()
            .all(|n| count(r, n, "starts") == 1)
    });
    let serves = ["rented", "stuck"].map(|name| group_in(&r.service_dir(name)));

    let begun = Instant::now();
    r.stop();
    r.tick();
    // The agents and the calls are gone at once. The services go on while their stop runs.
    assert!(begun.elapsed() < StdDuration::from_secs(20));
    assert_eq!(r.live(), []);
    assert_eq!(r.ended("c1").0, "cut off: hx was stopped");
    let names = ["rented", "alone", "stuck"];
    r.until("every stop runs", |r| {
        names.iter().all(|n| count(r, n, "stops") == 1)
    });
    assert!(serves.iter().all(|g| is_process_group_alive(*g)) && !r.is_over());
    write(&r.data("alone"), "over", "");
    write(&r.data("rented"), "over", "");
    r.until("two are over", |_| !is_process_group_alive(serves[0]));

    // The owner goes on: the end that has begun comes first.
    r.pass(1);
    r.goes_on();
    r.until("the first one serves again", |r| {
        count(r, "rented", "starts") == 2
    });
    assert!(r.keeper().is_some());
    assert_eq!(count(&r, "stuck", "starts"), 1);
    assert!(is_process_group_alive(serves[1]));
    let stop = group_in(&r.service_dir("stuck").join("stop"));
    r.pass(2);
    assert!(![serves[1], stop].iter().any(|g| is_process_group_alive(*g)));
    r.until("the other one too", |r| count(r, "stuck", "starts") == 2);
    assert_eq!(names.map(|n| count(&r, n, "stops")), [1, 1, 1]);
}

#[test]
fn a_drop_and_the_end_of_the_goal_run_the_stop_and_a_new_set_does_not() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let stop = "#!/bin/sh\necho $PWD >> \"$HX_DATA/stops\"\nask wake 'It is off.'\n";
    let programs = [("serve", SERVE), ("stop", stop)];
    let stops = r.data("rented").join("stops");
    let count = || {
        fs::read_to_string(&stops)
            .unwrap_or_default()
            .lines()
            .count()
    };
    r.instrument(&keeper, "rented", &programs);
    r.service_says("rented", "hello");
    r.instrument(&keeper, "rented", &programs);
    r.service_says("rented", "hello");
    assert_eq!(count(), 0);
    let group = group_in(&r.service_dir("rented"));
    r.asks(&keeper, &["instrument", "rented", "--drop", "Too dear."]);
    r.until("it is off", |_| !is_process_group_alive(group));
    assert_eq!(count(), 1);
    let said = wakes(r.l()).unwrap().pop().unwrap();
    assert_eq!((&*said.instrument, &*said.text), ("rented", "It is off."));
    r.pass(3);
    assert_eq!(count(), 1);

    r.instrument(&keeper, "rented", &programs);
    r.service_says("rented", "hello");
    r.owner(OwnerDecision::End).unwrap();
    r.run(false);
    assert_eq!(count(), 2);
}
