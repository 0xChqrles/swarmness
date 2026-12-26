//! The loop of a goal with a keeper and workers (`docs/spec/12-strategist-and-owner-loop.md` §15,
//! `docs/spec/07-quota.md` §13).
//!
//! The test plays every agent: a session is a sleeping process, and it ends when the test says how.
//! Everything else is real: the wall, git, the instrument, the page, and the program behind `./ask`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
use hx_adapters::accounts::{Account, Limits, Tools};
use hx_adapters::adapter::{Adapter, ClassifyContext};
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::types::{
    Clearance, EndClass, LegStartSpec, LimitWhat, NormalEvent, NormalEventKind, ParsedStream,
    PreflightOutcome, ProviderKind, QuotaProbeRow, SessionHandle, StopReason, PAID_USAGE,
};
use hx_adapters::wall::SANDBOX_EXEC;
use hx_adapters::{
    is_process_group_alive, spawn_in_process_group, stop_process_group, AdapterError,
};
use hx_bench::alerts::MemoryAlertSink;
use hx_bench::ask::{parse, Reply, Request};
use hx_bench::common::Result as BenchResult;
use hx_bench::goal::start_goal;
use hx_bench::host_faults::{DiskSpaceProbe, DiskUsage, FakeNetworkProbe};
use hx_bench::keeper_loop::{run_goal, wake_reason, KeeperConfig};
use hx_bench::owner_decisions::{apply_owner_decision, OwnerDecision};
use hx_bench::supervisor::{
    send_owner_command, OwnerCommand, Supervisor, SupervisorConfig, TestHostClockBridge,
};
use hx_core::keeper::*;
use hx_core::{record_charter, Ledger};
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
}

struct Player {
    vendor: ProviderKind,
    /// What the vendor says when it is asked about the limits.
    limits: Vec<QuotaProbeRow>,
    clock: Arc<TestClock>,
}

fn end_file(handle: &SessionHandle) -> PathBuf {
    handle.raw_stdout.with_file_name("end")
}

impl Adapter for Player {
    fn tool_name(&self) -> &str {
        self.vendor.as_str()
    }

    fn preflight(&self) -> PreflightOutcome {
        PreflightOutcome::ok(
            self.tool_name(),
            "1.2.3",
            Clearance::Sealed,
            self.clock.now(),
        )
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>, AdapterError> {
        Ok(self.limits.clone())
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
        let child = spawn_in_process_group(Command::new("/bin/sleep").arg("300"))?;
        Ok(SessionHandle {
            leg: spec.leg.clone(),
            tool: spec.tool.clone(),
            tool_version: "1.2.3".to_string(),
            pid: child.id(),
            pgid: child.id(),
            session: None,
            clone: spec.clone.clone(),
            raw_stdout,
            raw_stderr,
            started_at: self.clock.now(),
            stopped_by_harness: None,
            exit_code: None,
            signal: None,
            pack_env: BTreeMap::new(),
        })
    }

    fn events(&self, handle: &SessionHandle) -> Result<ParsedStream, AdapterError> {
        let Ok(raw) = fs::read(end_file(handle)) else {
            return Ok(ParsedStream::default());
        };
        let played: Played = serde_json::from_slice(&raw)?;
        let at = self.clock.now();
        let events = played.events.into_iter().enumerate();
        Ok(ParsedStream {
            events: events
                .map(|(n, kind)| NormalEvent::new(n as u64, at, kind))
                .collect(),
            auth_error: played.auth_error,
            ..ParsedStream::default()
        })
    }

    fn resume(&self, _: &SessionHandle, _: &str) -> Result<SessionHandle, AdapterError> {
        Err(AdapterError::ResumeFailed("no session is resumed".into()))
    }

    fn stop(&self, handle: &mut SessionHandle, why: StopReason) -> Result<(), AdapterError> {
        handle.stopped_by_harness = Some(why);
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

    fn classify(&self, _: &SessionHandle, _: &ClassifyContext) -> Result<EndClass, AdapterError> {
        panic!("the loop does not classify: it would hide a limit")
    }
}

struct FakeTools {
    /// The accounts for which usage beyond the plan is on.
    paid: Mutex<Vec<String>>,
    accounts: Mutex<Vec<Account>>,
    clock: Arc<TestClock>,
}

impl Tools for FakeTools {
    fn accounts(&self) -> Result<Vec<Account>, AdapterError> {
        Ok(self.accounts.lock().unwrap().clone())
    }

    fn adapter(&self, a: &Account, wall: &Path) -> Result<Box<dyn Adapter>, AdapterError> {
        assert!(wall.is_file());
        let row = QuotaProbeRow {
            provider: a.vendor.to_string(),
            window: PAID_USAGE.to_string(),
            used_fraction: None,
            resets_at: None,
            window_duration_secs: None,
            source: "test".to_string(),
            observed_at: self.clock.now(),
        };
        let is_paid = self.paid.lock().unwrap().contains(&a.id);
        Ok(Box::new(Player {
            vendor: a.vendor,
            limits: is_paid.then_some(row).into_iter().collect(),
            clock: self.clock.clone(),
        }))
    }

    fn change(&self, id: &str, how: &mut dyn FnMut(&mut Account)) -> Result<Account, AdapterError> {
        let mut all = self.accounts.lock().unwrap();
        let account = all.iter_mut().find(|a| a.id == id).unwrap();
        how(account);
        Ok(account.clone())
    }
}

struct PlentyOfDisk;

impl DiskSpaceProbe for PlentyOfDisk {
    fn usage(&self, _: &Path) -> BenchResult<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 1_000,
            available_bytes: 900,
        })
    }
}

// --- the rig -------------------------------------------------------------------------------------

struct Rig {
    tmp: Arc<TempDir>,
    project: PathBuf,
    home: PathBuf,
    work: PathBuf,
    clock: Arc<TestClock>,
    tools: Arc<FakeTools>,
    sup: Option<Supervisor<MemoryAlertSink>>,
}

/// It prints the number in the file `n`; the start has 4.
const NUMBER: &str = "#!/bin/sh\ncat \"$1/n\"\n";
/// It prints the version that it is called for.
const NAME: &str = "#!/bin/sh\necho \"this is $2\"\n";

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
        let tmp = TempDir::new().unwrap();
        let top = fs::canonicalize(tmp.path()).unwrap();
        let root = top.join("root");
        for id in accounts {
            fs::create_dir_all(root.join("accounts").join(id)).unwrap();
        }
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
            already_here: false,
            limits: Limits::default(),
        };
        let tools = Arc::new(FakeTools {
            paid: Mutex::default(),
            accounts: Mutex::new(accounts.iter().map(account).collect()),
            clock: clock.clone(),
        });
        Self::goal(Arc::new(tmp), "shop", clock, tools)
    }

    /// Another goal of the same owner, with the same accounts.
    fn beside(&self, project: &str) -> Self {
        let (clock, tools) = (self.clock.clone(), self.tools.clone());
        Self::goal(self.tmp.clone(), project, clock, tools)
    }

    fn goal(
        tmp: Arc<TempDir>,
        project: &str,
        clock: Arc<TestClock>,
        tools: Arc<FakeTools>,
    ) -> Self {
        let top = fs::canonicalize(tmp.path()).unwrap();
        let (root, project) = (top.join("root"), top.join(project));
        write(&project, "n", "4\n");
        write(&project, ".gitignore", "cache/\n");
        let home = start_goal(&root, &project, "Make it better.").unwrap();
        let work = root
            .join("work")
            .join(home.strip_prefix(root.join("goals")).unwrap());
        let mut rig = Self {
            tmp,
            project,
            home,
            work,
            clock,
            tools,
            sup: None,
        };
        rig.start();
        rig
    }

    fn top(&self) -> PathBuf {
        fs::canonicalize(self.tmp.path()).unwrap()
    }

    /// Starts a supervisor. One that was there is gone without a word, as after a crash.
    fn start(&mut self) {
        self.sup = None;
        let (pack, repo) = (self.home.join("pack"), self.home.join("versions.git"));
        let eval = self.home.join("eval");
        let mut cfg = SupervisorConfig::new(&self.home, &self.work, pack, repo, eval);
        cfg.require_charter = true;
        let sup = Supervisor::start_multi(
            cfg,
            Vec::new(),
            self.clock.clone(),
            Arc::new(TestHostClockBridge::new(self.clock.clone())),
            Arc::new(FakeNetworkProbe::new(true)),
            Arc::new(PlentyOfDisk),
            MemoryAlertSink::new(),
        )
        .unwrap();
        let config = KeeperConfig {
            root: self.top().join("root"),
            work: self.work.clone(),
            project: self.project.clone(),
            tools: self.tools.clone(),
            ask_program: PathBuf::from(env!("CARGO_BIN_EXE_hx-ask-goal")),
        };
        self.sup = Some(sup.with_keeper(config).unwrap());
    }

    fn sup(&mut self) -> &mut Supervisor<MemoryAlertSink> {
        self.sup.as_mut().unwrap()
    }

    fn l(&self) -> &Ledger {
        self.sup.as_ref().unwrap().ledger()
    }

    fn tick(&mut self) {
        self.sup().tick().unwrap();
    }

    /// Lets time pass as it does for a Mac that is awake.
    fn pass(&mut self, minutes: i64) {
        for _ in 0..minutes {
            self.clock.advance_mins(1);
            self.tick();
        }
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

    /// One session asks, and hx answers in its next pass.
    fn ask(&mut self, session: &Session, line: &[&str]) -> (bool, String) {
        let words: Vec<String> = line.iter().map(|w| w.to_string()).collect();
        let folder = self.folder(session);
        let id = format!("{}-7", Utc::now().timestamp_nanos_opt().unwrap());
        let request = Request {
            id: id.clone(),
            ask: parse(&words).unwrap(),
        };
        let raw = serde_json::to_string(&request).unwrap();
        write(&folder.join("outbox"), &format!("{id}.json"), &raw);
        self.tick();
        let raw = fs::read(folder.join("inbox").join(format!("{id}.json"))).unwrap();
        let reply: Reply = serde_json::from_slice(&raw).unwrap();
        assert_eq!(reply.id, id);
        (reply.ok, reply.text)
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
        let now = self.clock.now();
        apply_owner_decision(self.sup().ledger_mut(), &decision, now)
    }

    fn owner_says(&mut self, text: &str) {
        let text = text.to_string();
        self.owner(OwnerDecision::Say { text }).unwrap();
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

    // The instrument.

    /// The keeper puts this program in use.
    fn instrument(&mut self, keeper: &Session, run: &str) -> String {
        let draft = self.work.join("keeper/instrument");
        program(&draft.join("run"), run);
        let said = self.asks(keeper, &["instrument", "It reads the number."]);
        let id = said.split(' ').next().unwrap().to_string();
        assert_eq!(said, format!("{id} is in use"));
        id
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

    fn measures(&self, id: &str) -> Vec<Measure> {
        self.version(id).measures
    }

    /// How the last measure of this version ended.
    fn measured(&mut self, id: &str) -> (String, String) {
        self.until(&format!("{id} is measured"), |r| {
            r.measures(id).last().is_some_and(|m| m.end.is_some())
        });
        let last = self.measures(id).pop().unwrap();
        (last.end.unwrap(), last.result.unwrap_or_default())
    }

    /// The first time that the instrument says "not yet" of this version.
    fn waits(&mut self, id: &str) {
        self.until(&format!("{id} waits"), |r| {
            r.measures(id).last().is_some_and(|m| m.asked_at.is_some())
        });
    }

    /// The worker of `task` writes `n` and asks for a measure of it.
    fn asks_measure(&mut self, task: &str, n: &str) -> String {
        let worker = self.worker(task).expect("a worker runs");
        write(&self.folder(&worker).join("project"), "n", n);
        let said = self.asks(&worker, &["measure"]);
        let id = said.split(' ').next().unwrap().to_string();
        assert_eq!(
            said,
            format!("{id} is being measured; ./ask look {id} shows the result")
        );
        id
    }

    fn prompt(&self, session: &Session) -> String {
        let dir = self.home.join("sessions").join(&session.id);
        fs::read_to_string(dir.join("prompt.md")).unwrap()
    }

    /// Whether a shell inside the wall of this session can do it.
    fn can(&self, session: &Session, script: &str) -> bool {
        let wall = self.home.join("sessions").join(&session.id).join("wall.sb");
        let mut shell = Command::new(SANDBOX_EXEC);
        shell.arg("-f").arg(wall).args(["/bin/sh", "-c", script]);
        shell.current_dir(self.folder(session));
        shell.output().unwrap().status.success()
    }

    fn port(&self) -> u16 {
        let raw = fs::read(self.home.join("goal.json")).unwrap();
        let goal: GoalFile = serde_json::from_slice(&raw).unwrap();
        goal.port.unwrap()
    }

    /// What the page answers to one line, while hx makes its passes.
    fn page_says(&mut self, line: &str) -> String {
        let (port, line) = (self.port(), format!("{line}\n"));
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
        self.until("the page answers", |_| asking.is_finished());
        asking.join().unwrap()
    }
}

impl Drop for Rig {
    /// Nothing that a test started outlives it.
    fn drop(&mut self) {
        let mut folders = vec![self.home.join("page")];
        for name in ["sessions", "measures"] {
            let entries = fs::read_dir(self.home.join(name)).into_iter().flatten();
            folders.extend(entries.flatten().map(|e| e.path()));
        }
        let files = folders
            .iter()
            .filter_map(|f| fs::read_dir(f).ok())
            .flatten();
        for file in files.flatten().map(|f| f.path()) {
            let raw = fs::read(&file).unwrap_or_default();
            let leader: Value = serde_json::from_slice(&raw).unwrap_or_default();
            if let Some(group) = leader["group"].as_u64() {
                stop_process_group(group as u32, StdDuration::from_millis(200));
            }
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
        auth_error: None,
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

// --- what wakes the keeper, from the ledger alone --------------------------------------------------

struct Records {
    _dir: TempDir,
    l: Ledger,
}

impl Records {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let mut l = Ledger::open(dir.path()).unwrap();
        let charter = "[goal]\nstatement = \"Do it.\"\n[done]\ntext = \"Do it.\"\n";
        record_charter(&mut l, GOAL, charter, "owner").unwrap();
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

    fn version(&mut self, measures: Value) {
        let version = json!({"id": "t1.1", "task": "t1", "from": "t0", "commit": "c",
            "left_out": [], "measures": measures});
        self.add("version.kept", "runner", version);
    }

    fn owner(&mut self, id: &str, text: &str) {
        let said = json!({"id": id, "who": "owner", "text": text});
        self.add("message.said", "owner", said);
    }

    fn why(&self) -> Option<String> {
        wake_reason(&self.l, &[], &[], Utc::now()).unwrap()
    }
}

const NOTHING: &str = "nothing is running and nothing is planned";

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
    let measured = |end: &str, result: &str| {
        let measure = json!({"instrument": "o1", "end": end, "result": result});
        after(&move |r| {
            let mut measure = measure.clone();
            measure["at"] = json!(Utc::now());
            r.version(json!([measure]));
        })
    };
    assert_eq!(
        measured("measured", "a table\n41 of 44 pass\n"),
        "t1.1 was measured: 41 of 44 pass"
    );
    assert_eq!(
        measured("failed, exit code 3", "no such file"),
        "t1.1 was measured: failed, exit code 3: no such file"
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

    // Not yet: said once, and not as a result.
    let waits = json!([{"instrument": "o1", "result": "40 %", "asked_at": Utc::now()}]);
    r.version(waits);
    assert_eq!(
        r.why().unwrap(),
        "the instrument says of t1.1: not yet: 40 %"
    );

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
fn a_worker_that_is_at_work_reads_its_own_results() {
    let mut r = Records::new();
    r.keeper("w1", "ended", json!({}));
    r.task("t1", "running");
    let done = json!({"instrument": "o1", "end": "measured", "result": "5", "at": Utc::now()});
    r.version(json!([done]));
    assert_eq!(r.why(), None);
    r.task("t1", "ended");
    assert_eq!(r.why().unwrap(), "t1 ended; t1.1 was measured: 5");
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
    for end in ["stopped: too slow", "the instrument changed"] {
        r.version(json!([{"instrument": "o1", "end": end, "at": Utc::now()}]));
    }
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
}

#[test]
fn while_something_is_under_way_nothing_is_missing() {
    let cases: [&dyn Fn(&mut Records); 3] = [
        &|r| r.task("t1", "open"),
        &|r| r.task("t1", "running"),
        &|r| r.version(json!([{"instrument": "o1"}])),
    ];
    for add in cases {
        let mut r = Records::new();
        r.keeper("w1", "ended", json!({}));
        add(&mut r);
        assert_eq!(r.why(), None);
    }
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
        "instrument",
        "project/n",
        "outbox",
        "inbox",
    ] {
        assert!(folder.join(name).exists(), "{name}");
    }
    let prompt = fs::read_to_string(r.home.join("sessions/w1/prompt.md")).unwrap();
    assert!(prompt.contains("The goal: Make it better.\n"), "{prompt}");
    write(&folder, "notes.md", "remember");
    write(&folder, "project/of-the-keeper", "gone at the next start");

    // The real program behind `./ask`, while hx makes its passes.
    let mut script = Command::new(folder.join("ask"));
    script.args(["task", "Write it.\nAll of it.", "--from", "hx/t0"]);
    let asking = std::thread::spawn(move || script.output().unwrap());
    let start = Instant::now();
    while !asking.is_finished() && start.elapsed() < StdDuration::from_secs(30) {
        r.tick();
        std::thread::sleep(StdDuration::from_millis(10));
    }
    let said = asking.join().unwrap();
    assert_eq!(said.stdout, b"t1 is open, from t0\n");
    assert_eq!(said.status.code(), Some(0));

    let worker = r.worker("t1").unwrap();
    assert_eq!(worker.id, "w2");
    assert_ne!(worker.account, keeper.account);
    assert_eq!(r.task("t1").state, TaskState::Running);
    let prompt = fs::read_to_string(r.home.join("sessions/w2/prompt.md")).unwrap();
    assert!(prompt.contains("Write it.\nAll of it."));
    assert!(!prompt.contains("cut off") && !prompt.contains("Make it better."));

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
    let mut r = Rig::new(&["claude-1", "codex-1", "claude-2"]);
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
    let prompt = r.home.join("sessions").join(&next.id).join("prompt.md");
    let prompt = fs::read_to_string(prompt).unwrap();
    assert!(prompt.contains("An earlier session on this task was cut off."));
    // The same files are not a new version.
    r.end(&next, "Done.");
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
    let mut r = Rig::new(&["claude-1", "claude-2", "agy-1"]);
    r.tools.paid.lock().unwrap().push("agy-1".to_string());
    r.open(&[&["First.", "--model", "claude-2"]]);
    let worker = r.worker("t1").unwrap();
    r.end_as(&worker, signed_out());
    assert_eq!(r.task("t1").state, TaskState::Open);
    // The first pass finds that agy-1 would cost more.
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(keeper.why.as_deref(), Some(NOTHING));
    let look = r.asks(&keeper, &["look"]);
    let waits = "open\n  t1  waits for claude-2 (claude-2 is signed out): First.";
    assert!(look.contains(waits), "{look}");

    // With paid usage it is the same, and the keeper hears it at once.
    let second = ["task", "Second.", "--from", "t0", "--model", "agy"];
    let said = r.asks(&keeper, &second);
    let waits = "t2 is open, from t0; it waits for agy until ";
    assert!(said.starts_with(waits), "{said}");
    assert!(said.ends_with(" (paid extra usage is on)"), "{said}");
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
fn the_keeper_says_who_it_is_and_another_serves_while_that_one_is_used_up() {
    let mut r = Rig::new(&["claude-1", "claude-2", "codex-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!((&*keeper.account, &keeper.model), ("claude-1", &None));
    let said = r.asks(&keeper, &["keeper", "claude-2/big"]);
    assert!(said.starts_with("you are claude-2/big from your next session on"));
    for (who, why) in [
        ("claude-9", "there is no account claude-9"),
        ("agy/x", "no account of agy is connected"),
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

    // While it is used up, the owner is heard all the same.
    let until = r.clock.now() + Duration::hours(3);
    let keeper = r.keeper().unwrap();
    r.end_as(&keeper, limit(until));
    assert_eq!(who(&r), ("codex-1".to_string(), None));
    r.clock.set(until + Duration::minutes(1));
    r.owner_says("And now?");
    r.end_keeper();
    assert_eq!(who(&r), big());
}

#[test]
fn a_keeper_that_failed_as_the_one_it_named_is_not_tried_again() {
    for at_the_start in [true, false] {
        let mut r = Rig::new(&["claude-1", "claude-2"]);
        r.tick();
        let keeper = r.keeper().unwrap();
        let name = if at_the_start { "no-such-model" } else { "big" };
        let who = format!("claude-2/{name}");
        r.asks(&keeper, &["keeper", &who]);
        r.end(&keeper, "");
        if at_the_start {
            r.tick();
        } else {
            let keeper = r.keeper().unwrap();
            assert_eq!(keeper.model.as_deref(), Some("big"));
            r.end_as(&keeper, broken());
        }
        let next = r.keeper().unwrap();
        assert_eq!((next.model, next.next_keeper), (None, None));
        let why = next.why.unwrap();
        let failed = format!("your last session, as {who}, failed: ");
        assert!(why.contains(&failed), "{why}");
        // Not again when its rest is over either.
        r.pass(30);
        r.owner_says("Hello.");
        r.end_keeper();
        assert_eq!(r.keeper().unwrap().model, None);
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

#[test]
fn a_silent_keeper_is_ended_and_woken_again() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    // The Mac slept: nobody was silent then.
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
    perl.stdout(std::process::Stdio::null());
    perl.stderr(std::process::Stdio::null());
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

fn lives(pid: u32) -> bool {
    let mut ps = Command::new("/bin/ps");
    ps.args(["-p", &pid.to_string()])
        .output()
        .unwrap()
        .status
        .success()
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
    let mut terminal = Command::new("/usr/bin/script")
        .args(["-q", "/dev/null", "/bin/sh", "-c"])
        .arg("cd \"$0\" && echo $$ > \"$1\" && sleep 60")
        .args([&deep, &shell])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let owner = number_in(&shell);

    r.end(&first, "Done.");
    assert_eq!([left, of_another, owner].map(lives), [false, true, true]);
    // A stop ends the rest of this goal, and what the keeper left too.
    let of_keeper = leaves_behind(&r.work.join("keeper"), &r.top().join("keeper"));
    assert!(r.sup().execute_stop().unwrap());
    assert_eq!(
        [of_another, of_keeper, owner].map(lives),
        [false, false, true]
    );
    terminal.kill().unwrap();
    terminal.wait().unwrap();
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

#[test]
fn whatever_ends_the_engine_ends_the_agents_and_the_page() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    put_online(&mut r, &keeper, "one");
    r.page_says("hello");
    let groups = [pid_of(&r, &keeper), group_in(&r.home.join("page"))];
    run_goal(r.sup(), &true.into()).unwrap();
    assert!(!groups.iter().any(|g| is_process_group_alive(*g)));
    assert_eq!(r.live(), []);
}

#[test]
fn a_stop_ends_everything_and_going_on_takes_it_up_again() {
    let mut r = Rig::new(&["claude-1", "claude-2", "claude-3"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["task", "Write it."]);
    r.instrument(
        &keeper,
        "#!/bin/sh\necho begun >> \"$TMPDIR/begun\"\nsleep 300\n",
    );
    let worker = r.worker("t1").unwrap();
    write(&r.folder(&worker), "project/half.txt", "half");
    let id = r.asks_measure("t1", "5\n");
    let dir = r.home.join("measures").join(format!("{id}-1"));
    r.until("the instrument runs", |_| dir.join("tmp/begun").exists());
    let mut groups: Vec<u32> = [&keeper, &worker].map(|s| pid_of(&r, s)).to_vec();
    groups.push(group_in(&dir));
    assert!(groups.iter().all(|g| is_process_group_alive(*g)));

    assert!(r.sup().execute_stop().unwrap());
    assert!(!groups.iter().any(|g| is_process_group_alive(*g)));
    assert_eq!(r.live(), []);
    assert_eq!(r.ends("t1"), [(worker.account, SessionEnd::Stopped)]);
    assert_eq!(r.task("t1").state, TaskState::Open);
    // The measure stays open.
    assert_eq!(r.measures(&id)[0].end, None);
    r.tick();
    assert!(r.sup().nothing_left_to_do());
    assert_eq!(r.live(), []);

    let home = r.home.clone();
    r.sup = None;
    let on = OwnerCommand::Resume { provider: None };
    assert!(
        send_owner_command(&home, on, Utc::now(), StdDuration::ZERO)
            .unwrap()
            .ok
    );
    r.start();
    r.tick();
    assert!(r.keeper().is_some() && r.worker("t1").is_some());
    // It is called again, with what it had.
    r.until("the instrument runs again", |_| {
        fs::read_to_string(dir.join("tmp/begun")).unwrap() == "begun\nbegun\n"
    });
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
    r.start();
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
fn a_worker_may_look_and_measure_and_nothing_else() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.open(&[&["Write it."]]);
    let worker = r.worker("t1").unwrap();
    for line in [
        &["task", "More."][..],
        &["stop", "t1", "why"],
        &["instrument", "Mine."],
        &["instrument", "--drop", "Yours."],
        &["page"],
        &["give", "t0", "Done."],
        &["measure", "t0"],
        &["say", "Hello."],
        &["wait", "3d"],
        &["keeper", "claude-1"],
    ] {
        let said = r.is_refused(&worker, line);
        assert_eq!(said, "that is for the keeper; you have measure and look");
    }
    assert_eq!(
        r.is_refused(&worker, &["measure"]),
        "there is no instrument in use"
    );
    assert!(r.asks(&worker, &["look"]).contains("running\n  t1  "));
    assert!(r.asks(&worker, &["look", "t1"]).contains("Write it."));
    // The owner's words are for the keeper.
    r.owner_says("Secret.");
    assert!(!r.asks(&worker, &["look"]).contains("Secret."));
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

    let refused: [(&[&str], &str); 10] = [
        (&["task", "More."], "say --from"),
        (&["task", "More.", "--from", "t9"], "there is no version t9"),
        (
            &["task", "More.", "--from", "t0", "--model", "codex"],
            "no account of codex is connected",
        ),
        (
            &["task", "More.", "--from", "t0", "--model", "other/x"],
            "say claude, codex, agy or an account of ./ask look, with /NAME for a model",
        ),
        (
            &["instrument", "--drop", "x"],
            "there is no instrument in use",
        ),
        (&["measure", "t1"], "there is no instrument in use"),
        (&["stop", "t1.1", "x"], "t1.1 is not being measured"),
        (&["page"], "page/serve is missing or cannot be started"),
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
        "accounts\n  claude-1  not known how much is used\n",
        "\nno instrument is in use\n",
        "\nended\n  t1  stopped: wrong direction",
    ] {
        assert!(look.contains(line), "{line}: {look}");
    }
    let look = r.asks(&k, &["look", "t1"]);
    assert_eq!(
        look,
        "t1, from t0, stopped\nFirst.\nwhy it is stopped: wrong direction\nversion t1.1, from t0"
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

// --- the instrument -------------------------------------------------------------------------------

const FOUR: [&str; 4] = ["claude-1", "claude-2", "claude-3", "claude-4"];

#[test]
fn what_the_program_prints_is_the_result() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let id = r.instrument(&keeper, NUMBER);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    let prompt = r.prompt(&worker);
    let files = r.home.join("instruments").join(&id);
    assert!(prompt.contains(&*files.to_string_lossy()), "{prompt}");
    assert!(prompt.contains("It reads the number.") && prompt.contains("`../ask measure`"));
    assert!(!prompt.contains("judge"));

    assert_eq!(r.asks_measure("t1", "5\n"), "t1.1");
    let five = ("measured".to_string(), "5".to_string());
    assert_eq!(r.measured("t1.1"), five);
    let look = r.asks(&worker, &["look", "t1"]);
    assert!(look.ends_with("\n  by o1, measured:\n5"), "{look}");
    // It has no meaning for hx: there is more than the start now, so the keeper says from where.
    assert_eq!(r.is_refused(&keeper, &["task", "More."]), "say --from");

    // A text that ends with a sentence. The version is measured again when it is asked for.
    let sentence = "#!/bin/sh\necho 'The first half drags.'\necho; echo 'The end is good.'\n";
    r.instrument(&keeper, sentence);
    r.asks(&keeper, &["measure", "t1"]);
    let (end, result) = r.measured("t1.1");
    assert_eq!(end, "measured");
    assert_eq!(result, "The first half drags.\n\nThe end is good.");
    assert_eq!(r.measures("t1.1").len(), 2);
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains("\nmeasured\n  t1.1  The end is good."),
        "{look}"
    );
    assert!(!r.home.join("measures/t1.1-1").exists(), "nothing is left");

    // The next keeper hears of it.
    r.end(&worker, "Done.");
    r.end(&keeper, "");
    let why = r.keeper().unwrap().why.unwrap();
    assert!(why.contains("t1.1 was measured: The end is good."), "{why}");
}

#[test]
fn not_yet_is_asked_again_and_holds_up_nothing() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    // Three calls for a version with 5, one for any other.
    let slow = "#!/bin/sh\n[ \"$(cat \"$1/n\")\" = 5 ] || { echo quick; exit; }\n\
                echo call >> \"$TMPDIR/calls\"\n\
                n=$(($(wc -l < \"$TMPDIR/calls\")))\n\
                echo \"$n of 3\"\n[ $n = 3 ] || exit 75\n";
    r.instrument(&keeper, slow);
    r.asks(&keeper, &["task", "First."]);
    r.asks(&keeper, &["task", "Second."]);
    r.end(&keeper, "");
    r.asks_measure("t1", "5\n");
    r.waits("t1.1");
    let keeper = r.keeper().expect("the first time wakes the keeper");
    let why = "the instrument says of t1.1: not yet: 1 of 3";
    assert_eq!(keeper.why.as_deref(), Some(why));
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains("\nwaiting\n  t1.1  not yet: 1 of 3"),
        "{look}"
    );
    r.end(&keeper, "");

    // Another one goes through meanwhile.
    r.asks_measure("t2", "6\n");
    assert_eq!(r.measured("t2.1").1, "quick");
    assert_eq!(r.measures("t1.1")[0].end, None);
    assert!(r.keeper().is_none(), "its worker reads it");

    r.pass(4);
    assert_eq!(r.measures("t1.1")[0].result.as_deref(), Some("1 of 3"));
    r.pass(1);
    r.until("it was asked again", |r| {
        r.measures("t1.1")[0].result.as_deref() == Some("2 of 3")
    });
    assert!(r.keeper().is_none(), "the second time wakes nobody");
    // The keeper does not wait for the time.
    r.owner_says("Is it ready?");
    r.tick();
    let keeper = r.keeper().unwrap();
    r.asks(&keeper, &["measure", "t1.1"]);
    let end = ("measured".to_string(), "3 of 3".to_string());
    assert_eq!(r.measured("t1.1"), end);
    assert_eq!(r.measures("t1.1").len(), 1);
}

#[test]
fn after_a_crash_a_measure_goes_on_and_nothing_is_started_twice() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    // It starts something once, notes that, and holds its call until `go` is there.
    let go = r.top().join("go");
    let run = format!(
        "#!/bin/sh\n[ -e \"$TMPDIR/job\" ] || echo new >> \"$TMPDIR/job\"\n\
         echo call >> \"$TMPDIR/calls\"\n\
         while [ ! -e '{}' ]; do sleep 0.05; done\n\
         [ -e \"$TMPDIR/asked\" ] || {{ touch \"$TMPDIR/asked\"; exit 75; }}\n\
         cat \"$TMPDIR/job\"\n",
        go.display()
    );
    r.instrument(&keeper, &run);
    r.asks(&keeper, &["task", "First."]);
    r.asks_measure("t1", "5\n");
    let dir = r.home.join("measures/t1.1-1");
    let calls = |dir: &Path| fs::read_to_string(dir.join("tmp/calls")).unwrap_or_default();
    r.until("it is called", |_| calls(&dir) == "call\n");
    let group = group_in(&dir);
    r.start();
    assert!(!is_process_group_alive(group));
    r.until("it is called again", |_| calls(&dir) == "call\ncall\n");
    fs::write(&go, "").unwrap();
    r.waits("t1.1");
    // Also while it waits. A new process knows no time, so it asks at once.
    r.start();
    assert_eq!(r.measured("t1.1").1, "new");
    assert_eq!(r.measures("t1.1").len(), 1);
}

#[test]
fn a_result_can_come_from_the_keepers_own_hand() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let folder = r.folder(&keeper);
    let run = format!(
        "#!/bin/sh\nf='{}'/results/$(cat \"$1/n\")\n[ -e \"$f\" ] || {{ echo 'in the queue'; exit 75; }}\ncat \"$f\"\n",
        folder.display()
    );
    r.instrument(&keeper, &run);
    r.asks(&keeper, &["task", "First."]);
    r.asks_measure("t1", "5\n");
    r.waits("t1.1");
    write(&folder, "results/5", "It held for an hour.\n");
    // The worker reads the result, and the keeper is not started for it: so it is told.
    let said = r.asks(&keeper, &["measure", "t1.1"]);
    let until = "; you are not started for the result before t1 ends: ";
    assert!(said.contains(until), "{said}");
    assert_eq!(r.measured("t1.1").1, "It held for an hour.");
}

#[test]
fn a_program_that_fails_says_why() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(
        &keeper,
        "#!/bin/sh\necho so far\necho 'no such tool' >&2\nexit 3\n",
    );
    r.asks(&keeper, &["measure", "t0"]);
    let (end, result) = r.measured("t0");
    assert_eq!(end, "failed, exit code 3");
    assert_eq!(result, "so far\nno such tool");
    // No interpreter: the wall's program says it.
    r.instrument(&keeper, "#!/no/such/shell\n");
    r.asks(&keeper, &["measure", "t0"]);
    let (end, result) = r.measured("t0");
    assert!(
        end.starts_with("failed, ") && !result.is_empty(),
        "{end}: {result}"
    );
    r.instrument(&keeper, NAME);
    r.asks(&keeper, &["measure", "hx/t0"]);
    assert_eq!(r.measured("t0").1, "this is t0");
    // Only the end of a long text is kept.
    let long = "#!/bin/sh\nyes 'a line' | head -c 70000000\necho last\n";
    r.instrument(&keeper, long);
    r.asks(&keeper, &["measure", "t0"]);
    let (_, result) = r.measured("t0");
    assert!(result.ends_with("a line\nlast") && result.len() <= 4096);
}

#[test]
fn an_instrument_can_be_a_text() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let draft = r.folder(&keeper).join("instrument");
    write(&draft, "poem.txt", "It must sound like rain.\n");
    assert_eq!(
        r.asks(&keeper, &["instrument", "How it should sound."]),
        "o1 is in use; it has no run, so it measures nothing"
    );
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    for (who, line) in [(&keeper, &["measure", "t0"][..]), (&worker, &["measure"])] {
        assert_eq!(r.is_refused(who, line), "there is no run in the instrument");
    }
    let prompt = r.prompt(&worker);
    assert!(prompt.contains("How it should sound.") && !prompt.contains("measure"));
    let poem = r.home.join("instruments/o1/poem.txt");
    assert!(r.can(&worker, &format!("cat '{}'", poem.display())));

    // A link is a link in the copy too, wherever it leads.
    std::os::unix::fs::symlink("/etc/hosts", draft.join("link")).unwrap();
    r.asks(&keeper, &["instrument", "With a link."]);
    let link = r.home.join("instruments/o2/link");
    assert_eq!(fs::read_link(link).unwrap(), Path::new("/etc/hosts"));
}

#[test]
fn an_instrument_without_an_end_is_the_keepers_to_stop() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    r.instrument(&keeper, "#!/bin/sh\nwhile :; do sleep 1; done\n");
    r.asks(&keeper, &["measure", "t0"]);
    r.end(&keeper, "");
    let dir = r.home.join("measures/t0-1");
    r.pass(44);
    assert!(r.keeper().is_none());
    r.pass(2);
    let keeper = r.keeper().unwrap();
    let why = "the instrument has been at work for a long time on t0";
    assert_eq!(keeper.why.as_deref(), Some(why));
    r.end(&keeper, "");
    r.pass(50);
    assert!(r.keeper().is_none(), "it is told once");
    let group = group_in(&dir);
    assert!(is_process_group_alive(group), "and nobody else ends it");

    r.owner_says("Stop it.");
    r.tick();
    let keeper = r.keeper().unwrap();
    // The start has no dot in its name.
    assert_eq!(
        r.asks(&keeper, &["stop", "t0", "it never ends"]),
        "the measure of t0 is stopped"
    );
    assert!(!is_process_group_alive(group) && !dir.exists());
    let end = r.measures("t0").pop().unwrap().end;
    assert_eq!(end.as_deref(), Some("stopped: it never ends"));
}

#[test]
fn nobody_but_the_keeper_changes_what_measures() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    // The call itself tries too: its own output, the instrument, the keeper's notes, the records.
    let run = format!(
        "#!/bin/sh\nfor f in ../out \"$(dirname \"$0\")/run\" '{0}/notes.md' '{1}/events.jsonl' '{2}/n'\n\
         do echo 99 >> \"$f\" && echo \"wrote $f\"; done 2> /dev/null\n\
         cat '{0}/notes.md' && echo mine > \"$1/made\" && echo mine > \"$TMPDIR/made\" && echo done\n\
         cat '{1}/events.jsonl' 2> /dev/null\nexit 0\n",
        r.folder(&keeper).display(),
        r.home.display(),
        r.top().join("shop").display(),
    );
    write(&r.folder(&keeper), "notes.md", "my notes\n");
    let id = r.instrument(&keeper, &run);
    r.asks(&keeper, &["task", "First."]);
    let worker = r.worker("t1").unwrap();
    r.asks_measure("t1", "5\n");
    assert_eq!(r.measured("t1.1").1, "my notes\ndone");

    let home = r.home.display().to_string();
    assert!(r.can(&worker, &format!("cat '{home}/instruments/{id}/run'")));
    for script in [
        format!("echo x >> '{home}/instruments/{id}/run'"),
        format!("mkdir '{home}/measures/t1.1-2'"),
        format!("echo x >> '{home}/events.jsonl'"),
        format!("cat '{home}/events.jsonl'"),
        format!("ls '{}/keeper'", r.work.display()),
    ] {
        assert!(!r.can(&worker, &script), "{script}");
    }
    // The keeper reads all of them, and changes only its own.
    assert!(r.can(&keeper, &format!("cat '{home}/instruments/{id}/run'")));
    assert!(!r.can(&keeper, &format!("echo x >> '{home}/instruments/{id}/run'")));
}

#[test]
fn a_worker_without_the_instrument_does_not_hear_of_it() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    let id = r.instrument(&keeper, NUMBER);
    r.asks(&keeper, &["measure", "t0"]);
    r.measured("t0");
    r.asks(&keeper, &["task", "First.", "--no-instrument"]);
    let worker = r.worker("t1").unwrap();
    assert!(!r.prompt(&worker).contains("instrument"));
    assert_eq!(
        r.is_refused(&worker, &["measure"]),
        "that is for the keeper; you have look"
    );
    assert_eq!(
        r.is_refused(&worker, &["look", &id]),
        format!("there is no {id}")
    );
    assert_eq!(
        r.is_refused(&worker, &["look", "instrument"]),
        "there is no instrument"
    );
    for line in [&["look"][..], &["look", "t0"]] {
        let look = r.asks(&worker, line);
        assert!(
            !look.contains("measured") && !look.contains("instrument"),
            "{look}"
        );
    }
    let file = r.home.join("instruments").join(id).join("run");
    assert!(!r.can(&worker, &format!("cat '{}'", file.display())));
}

#[test]
fn a_new_instrument_ends_what_the_old_one_had_begun() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    // What it leaves running goes on while it waits, and ends with the measure.
    let left = r.folder(&keeper).join("left");
    let waits = "#!/bin/sh\n[ \"$(cat \"$1/n\")\" = 5 ] && while :; do sleep 1; done\n\
                 sleep 300 &\necho $! ; exit 75\n";
    r.instrument(&keeper, waits);
    r.asks(&keeper, &["measure", "t0"]);
    r.waits("t0");
    let pid: u32 = r.measures("t0")[0]
        .result
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    let lives = || {
        let ps = Command::new("/bin/ps")
            .args(["-p", &pid.to_string()])
            .output();
        ps.unwrap().status.success()
    };
    assert!(lives() && !left.exists());
    r.asks(&keeper, &["task", "First."]);
    r.asks_measure("t1", "5\n");
    let running = r.home.join("measures/t1.1-1");
    r.until("the other one runs", |_| running.join("pid.json").exists());
    let group = group_in(&running);

    let id = r.instrument(&keeper, NUMBER);
    r.tick();
    for version in ["t0", "t1.1"] {
        let (end, _) = r.measured(version);
        assert_eq!(end, "the instrument changed");
    }
    assert!(!is_process_group_alive(group) && !lives());
    r.asks(&keeper, &["measure", "t1.1"]);
    assert_eq!(r.measured("t1.1").1, "5");
    assert_eq!(r.measures("t1.1")[1].instrument, id);
}

#[test]
fn the_history_has_every_instrument_and_every_time_without_one() {
    let mut r = Rig::new(&FOUR);
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(
        r.asks(&keeper, &["look", "instrument"]),
        "there was no instrument yet"
    );
    r.instrument(&keeper, NUMBER);
    assert_eq!(
        r.asks(
            &keeper,
            &["instrument", "--drop", "It counted the wrong thing."]
        ),
        "no instrument is in use"
    );
    assert_eq!(
        r.is_refused(&keeper, &["measure", "t0"]),
        "there is no instrument in use"
    );
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains(": none in use: It counted the wrong thing."),
        "{look}"
    );
    r.instrument(&keeper, NUMBER);
    let history = r.asks(&keeper, &["look", "instrument"]);
    let lines: Vec<&str> = history.lines().map(str::trim).collect();
    let ends = [
        ": It reads the number.",
        ": none in use: It counted the wrong thing.",
        ": It reads the number.",
    ];
    assert_eq!(lines.len(), 3, "{history}");
    for ((line, id), end) in lines.iter().zip(["o3", "o2", "o1"]).zip(ends) {
        assert!(line.starts_with(id) && line.ends_with(end), "{line}");
    }
    let look = r.asks(&keeper, &["look", "o1"]);
    assert!(look.ends_with("/instruments/o1"), "{look}");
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
    assert_eq!(r.l().goal_state(GOAL).unwrap().as_deref(), Some("active"));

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
    assert_eq!(r.l().goal_state(GOAL).unwrap().as_deref(), Some("ended"));
    // Nobody works on, and the supervisor ends by itself.
    run_goal(r.sup(), &false.into()).unwrap();
    assert_eq!(r.live(), []);
    // The work is kept, and the copies of the project are gone.
    assert!(!r.work.join("t1").exists() && !r.work.join("keeper/project").exists());
    assert!(r.work.join("keeper/notes.md").exists());
    assert!(r.owner(OwnerDecision::End).is_err());
}

#[test]
fn the_owners_decisions_wait_for_no_supervisor() {
    let mut r = Rig::new(&["claude-1"]);
    r.sup = None;
    let home = r.home.clone();
    let send = |decision: OwnerDecision| {
        let command = OwnerCommand::Decide { decision };
        send_owner_command(&home, command, Utc::now(), StdDuration::ZERO).unwrap()
    };
    let say = |text: &str| send(OwnerDecision::Say { text: text.into() });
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

// --- the accounts ---------------------------------------------------------------------------------

#[test]
fn an_account_with_paid_usage_starts_nothing() {
    let mut r = Rig::new(&["claude-1", "claude-2"]);
    r.tools.paid.lock().unwrap().push("claude-1".to_string());
    r.tick();
    assert_eq!(r.live(), []);
    let all = r.tools.accounts().unwrap();
    assert!(all[0].limits.is_paid);
    // The next pass takes the other one, and nothing has failed.
    r.tick();
    let keeper = r.keeper().unwrap();
    assert_eq!(
        (keeper.id.as_str(), keeper.account.as_str()),
        ("w1", "claude-2")
    );
    let look = r.asks(&keeper, &["look"]);
    assert!(
        look.contains("claude-1  not used: paid extra usage is on"),
        "{look}"
    );
    r.asks(&keeper, &["task", "First."]);
    assert_eq!(r.worker("t1").unwrap().account, "claude-2");
    // Switched off: hx sees it by itself.
    r.tools.paid.lock().unwrap().clear();
    r.pass(11);
    r.asks(&keeper, &["task", "Second.", "--from", "t0"]);
    assert_eq!(r.worker("t2").unwrap().account, "claude-1");
}

// --- the page -------------------------------------------------------------------------------------

/// Answers `look` with what `./ask look` says, `write` by trying the records, else with `{}`.
const SERVE: &str = r#"#!/usr/bin/perl
use IO::Socket::INET;
$| = 1;
my $all = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $ENV{PORT},
    Listen => 5, ReuseAddr => 1) or die "no port: $!";
print "page {} is up\n";
while (my $one = $all->accept) {
    my $line = <$one>;
    if ($line =~ /look/) { print $one `./ask look`; }
    elsif ($line =~ /say/) { print $one `./ask say Hello.`; }
    elsif ($line =~ /end/) { print $one "bye"; exit 0; }
    else { print $one "page {}"; }
    close $one;
}
"#;

fn put_online(r: &mut Rig, keeper: &Session, name: &str) -> String {
    let page = r.folder(keeper).join("page");
    fs::create_dir_all(&page).unwrap();
    program(&page.join("serve"), &SERVE.replace("{}", name));
    r.asks(keeper, &["page"])
}

#[test]
fn a_page_stays_at_its_address() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    let said = put_online(&mut r, &keeper, "one");
    let port = r.port();
    assert_eq!(said, format!("the page is online: http://localhost:{port}"));
    assert_eq!(r.page_says("hello"), "page one");
    // It looks as the keeper does, and it can do nothing else.
    r.owner_says("Secret.");
    let look = r.page_says("look");
    assert!(
        look.starts_with("accounts\n") && !look.contains("Secret."),
        "{look}"
    );
    assert_eq!(r.page_says("say"), "the page can only look\n");
    let look = r.asks(&keeper, &["look", "page"]);
    assert!(
        look.starts_with("page/serve is running\npage one is up"),
        "{look}"
    );

    assert_eq!(put_online(&mut r, &keeper, "two"), said);
    assert_eq!(r.page_says("hello"), "page two");
    // The agents are stopped, and the page is not. The engine does not end either.
    assert!(r.sup().execute_stop().unwrap());
    r.tick();
    assert_eq!(r.live(), []);
    assert_eq!(r.page_says("hello"), "page two");
    assert!(!r.sup().nothing_left_to_do());

    // The engine is killed: the next one takes the address back.
    let group = group_in(&r.home.join("page"));
    r.start();
    assert!(!is_process_group_alive(group));
    assert_eq!(r.page_says("hello"), "page two");
    assert_eq!(r.port(), port);

    // The owner ends the goal, and the page with it.
    let group = group_in(&r.home.join("page"));
    r.owner(OwnerDecision::End).unwrap();
    r.tick();
    assert!(!is_process_group_alive(group));
    assert!(r.sup().nothing_left_to_do());
}

#[test]
fn a_page_that_ends_is_started_again_after_ten_seconds() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    put_online(&mut r, &keeper, "one");
    assert_eq!(r.page_says("end"), "bye");
    let ended = "page/serve has ended; it is started again in 10 seconds\npage one is up";
    let start = Instant::now();
    while r.asks(&keeper, &["look", "page"]) != ended {
        assert!(start.elapsed() < StdDuration::from_secs(30));
    }
    r.clock.advance_mins(1);
    assert_eq!(r.page_says("hello"), "page one");

    // One that ends at once does not come back at once.
    let serve = r.folder(&keeper).join("page/serve");
    program(&serve, "#!/bin/sh\necho broken\necho x >> starts\n");
    r.asks(&keeper, &["page"]);
    let starts = r.folder(&keeper).join("starts");
    r.until("it has started", |_| starts.exists());
    for _ in 0..20 {
        r.tick();
        std::thread::sleep(StdDuration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(&starts).unwrap(), "x\n");
    assert!(r.asks(&keeper, &["look", "page"]).ends_with("\nbroken"));

    assert_eq!(
        r.asks(&keeper, &["page", "--drop"]),
        "the page is not online any more"
    );
    r.pass(2);
    assert_eq!(fs::read_to_string(&starts).unwrap(), "x\n");
    assert_eq!(
        r.is_refused(&keeper, &["page", "--drop"]),
        "no page is online"
    );
    assert_eq!(
        r.is_refused(&keeper, &["look", "page"]),
        "no page is online"
    );
}

#[test]
fn a_taken_port_is_said_and_the_address_does_not_move() {
    let mut r = Rig::new(&["claude-1"]);
    r.tick();
    let keeper = r.keeper().unwrap();
    put_online(&mut r, &keeper, "one");
    let port = r.port();
    r.page_says("hello");
    r.asks(&keeper, &["page", "--drop"]);
    let other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    r.asks(&keeper, &["page"]);
    r.tick();
    let trouble = r.home.join("page/trouble");
    assert_eq!(
        fs::read_to_string(&trouble).unwrap(),
        format!("Another program uses the address of the page, http://localhost:{port}.")
    );
    drop(other);
    r.clock.advance_mins(1);
    assert_eq!(r.page_says("hello"), "page one");
    assert!(!trouble.exists());
    assert_eq!(r.port(), port);
}
