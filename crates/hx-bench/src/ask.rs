//! `./ask`: what the keeper and the workers may ask of hx
//! (`docs/spec/12-strategist-and-owner-loop.md` §15.3).
//!
//! A session writes a file into its `outbox/` and waits for one in its `inbox/`. It needs no
//! secret and no network, and the supervisor alone writes the ledger.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Local, Utc};
use hx_adapters::accounts::{pick, Account, Pick, Want};
use hx_core::keeper::{
    instruments, messages, next_id, sessions, tasks, versions, Instrument, InstrumentState,
    Measure, Message, Role, SessionState, Task, TaskState, Version, Who, GOAL, START,
};
use hx_core::{load_charter, Ledger};
use serde::{Deserialize, Serialize};

use crate::bench::BenchService;
use crate::common::{
    atomic_write_bytes, open_dir_nofollow, openat_regular_file_nofollow, plain,
    read_open_file_bounded, truncate_str_chars, Result,
};
use crate::instrument::instrument_dir;
use crate::keeper_loop::{
    find_task, find_version, fresh_dir, last_of_owner, record, refused, write_program, KeeperLoop,
    Over,
};
use crate::supervisor::withdraw;
use crate::versions::HandedOver;
use crate::worker_zone::write_inbox_file;

const MAX_REQUEST_BYTES: usize = 256 * 1024;
/// How long a session waits for its answer.
const ANSWER_WAIT: StdDuration = StdDuration::from_secs(60);
/// How long it still waits when hx has already taken the request.
const TAKEN_WAIT: StdDuration = StdDuration::from_secs(5);
/// The most of a text that one line of `look` shows.
const LINE_BYTES: usize = 100;
/// Names another request box than the one beside the script: that of the page.
pub(crate) const BOX: &str = "HX_BOX";
const TIMES: &str = "say a time such as 30m, 12h or 3d";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ask {
    Look {
        id: Option<String>,
    },
    Task {
        text: String,
        from: Option<String>,
        model: Option<String>,
        #[serde(default)]
        no_instrument: bool,
    },
    Stop {
        id: String,
        why: String,
    },
    Instrument {
        text: String,
        #[serde(default)]
        drop: bool,
    },
    Page {
        #[serde(default)]
        drop: bool,
    },
    Measure {
        id: Option<String>,
    },
    Say {
        text: String,
    },
    Give {
        id: String,
        text: String,
    },
    Wait {
        minutes: u64,
    },
    Keeper {
        who: String,
    },
}

/// `outbox/<id>.json`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub ask: Ask,
}

/// `inbox/<id>.json`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub id: String,
    pub ok: bool,
    pub text: String,
}

impl Reply {
    pub(crate) fn new(id: String, done: Result<String>) -> Self {
        let (ok, text) = match done {
            Ok(text) => (true, text),
            Err(e) => (false, plain(e)),
        };
        Self { id, ok, text }
    }
}

// --- the side of the session -------------------------------------------------------------------

const USAGE: [(&str, &str); 10] = [
    ("look", "ask look [ID]"),
    (
        "task",
        "ask task \"...\" [--from ID] [--model claude|codex|agy|ACCOUNT[/NAME]] [--no-instrument]",
    ),
    ("stop", "ask stop ID \"why\""),
    (
        "instrument",
        "ask instrument \"what it measures\", or ask instrument --drop \"why\"",
    ),
    ("page", "ask page, or ask page --drop"),
    ("measure", "ask measure [ID]"),
    ("say", "ask say \"...\""),
    ("give", "ask give ID \"...\""),
    ("wait", "ask wait 12h"),
    ("keeper", "ask keeper ACCOUNT[/NAME]"),
];

/// The error is the usage of that verb.
pub fn parse(args: &[String]) -> std::result::Result<Ask, String> {
    let verb = args.first().map(String::as_str).unwrap_or_default();
    let Some((_, usage)) = USAGE.iter().find(|(name, _)| *name == verb) else {
        return Err(USAGE.map(|(_, usage)| usage).join("\n"));
    };
    parse_verb(verb, &args[1..]).ok_or_else(|| match verb {
        "wait" => format!("{TIMES}: {usage}"),
        _ => usage.to_string(),
    })
}

fn parse_verb(verb: &str, args: &[String]) -> Option<Ask> {
    let mut words = Vec::new();
    let (mut from, mut model) = (None, None);
    let (mut no_instrument, mut drop) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let option = match (verb, arg.as_str()) {
            ("task", "--from") => &mut from,
            ("task", "--model") => &mut model,
            ("task", "--no-instrument") => {
                no_instrument = true;
                continue;
            }
            ("instrument" | "page", "--drop") => {
                drop = true;
                continue;
            }
            // A text may begin with dashes; one word that does is an option nobody knows.
            (_, word) if word.starts_with("--") && !word.contains(char::is_whitespace) => {
                return None;
            }
            _ => {
                words.push(arg.trim().to_string());
                continue;
            }
        };
        *option = Some(args.next()?.clone());
    }
    if words.iter().any(String::is_empty) {
        return None;
    }
    let mut words = words.into_iter();
    let first = words.next();
    let id = first.as_deref().map(id_of);
    let ask = match verb {
        "look" => Ask::Look { id },
        "measure" => Ask::Measure { id },
        "task" => Ask::Task {
            text: first?,
            from: from.as_deref().map(id_of),
            model,
            no_instrument,
        },
        "stop" => Ask::Stop {
            id: id?,
            why: words.next()?,
        },
        "instrument" => Ask::Instrument { text: first?, drop },
        "page" if first.is_none() => Ask::Page { drop },
        "page" => return None,
        "say" => Ask::Say { text: first? },
        "keeper" => Ask::Keeper { who: first? },
        "give" => Ask::Give {
            id: id?,
            text: words.next()?,
        },
        _ => Ask::Wait {
            minutes: minutes(&first?)?,
        },
    };
    words.next().is_none().then_some(ask)
}

/// An ID, also when it is written as the tag of a version, `hx/t3.1`.
fn id_of(word: &str) -> String {
    word.strip_prefix("hx/").unwrap_or(word).to_string()
}

fn minutes(time: &str) -> Option<u64> {
    let unit = time.chars().next_back()?;
    let minutes = match unit {
        'm' => 1,
        'h' => 60,
        'd' => 24 * 60,
        _ => return None,
    };
    let count: u64 = time.strip_suffix(unit)?.parse().ok()?;
    count.checked_mul(minutes).filter(|m| *m > 0)
}

/// Sends a request from `folder` and prints the reply: 0 yes, 1 no, 3 no answer in 60 s.
pub fn client(folder: &Path, args: &[String]) -> i32 {
    client_within(folder, args, ANSWER_WAIT, TAKEN_WAIT)
}

fn client_within(folder: &Path, args: &[String], wait: StdDuration, taken: StdDuration) -> i32 {
    let ask = match parse(args) {
        Ok(ask) => ask,
        Err(usage) => return say(&usage, 1),
    };
    match exchange(folder, ask, wait, taken) {
        Ok(Some(reply)) => say(&reply.text, i32::from(!reply.ok)),
        Ok(None) => say("no answer yet: hx may be stopped. Try once more.", 3),
        Err(e) => say(&plain(e), 1),
    }
}

/// Prints without a panic when nobody reads it.
fn say(text: &str, code: i32) -> i32 {
    let _ = writeln!(std::io::stdout(), "{text}");
    code
}

fn exchange(
    folder: &Path,
    ask: Ask,
    wait: StdDuration,
    taken: StdDuration,
) -> Result<Option<Reply>> {
    let millis = Utc::now().timestamp_millis();
    let id = format!("{millis}-{}", std::process::id());
    let name = format!("{id}.json");
    let request = serde_json::to_vec(&Request { id, ask })?;
    if request.len() > MAX_REQUEST_BYTES {
        return Err(refused(
            "that is too long: write it into a file and name the file",
        ));
    }
    let outbox = folder.join("outbox").join(&name);
    let inbox = folder.join("inbox").join(&name);
    atomic_write_bytes(&outbox, &request)?;
    if let Some(reply) = await_reply(&inbox, wait) {
        return Ok(Some(reply));
    }
    // Whoever renames the file decides: here nothing was done, there an answer comes.
    if withdraw(&outbox) {
        return Ok(None);
    }
    Ok(await_reply(&inbox, taken))
}

fn await_reply(inbox: &Path, wait: StdDuration) -> Option<Reply> {
    let start = Instant::now();
    loop {
        let raw = fs::read(inbox).ok();
        let reply = raw.and_then(|raw| serde_json::from_slice(&raw).ok());
        if reply.is_some() || start.elapsed() >= wait {
            return reply;
        }
        std::thread::sleep(StdDuration::from_millis(50));
    }
}

// --- the side of the supervisor ------------------------------------------------------------------

/// What an earlier program left in a request box is not answered any more.
pub(crate) fn fresh_box(folder: &Path) -> Result<()> {
    fresh_dir(&folder.join("outbox"))?;
    fresh_dir(&folder.join("inbox"))
}

/// Makes the request box of a session, and its `ask`.
pub(crate) fn prepare(folder: &Path, program: &Path) -> Result<()> {
    fresh_box(folder)?;
    let program = program.to_string_lossy();
    // Between double quotes the shell still reads these.
    if program.contains(['"', '$', '`', '\\', '\n']) {
        return Err(refused(
            "the folder of hx has a sign in its name that a shell reads",
        ));
    }
    let script = format!(
        "#!/bin/sh\nhere=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
         exec \"{program}\" \"${{{BOX}:-$here}}\" \"$@\"\n"
    );
    write_program(&folder.join("ask"), &script)
}

/// Takes the requests out of a box, oldest first. One that cannot be read is deleted.
pub(crate) fn take_requests(folder: &Path) -> Vec<Request> {
    let outbox = folder.join("outbox");
    let Ok(dir) = open_dir_nofollow(&outbox) else {
        return Vec::new();
    };
    let entries = fs::read_dir(&outbox).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json") && !name.starts_with('.'))
        .collect();
    names.sort();
    let mut requests = Vec::new();
    for name in names {
        let taken = format!("{name}.taken");
        // The session took it back.
        if fs::rename(outbox.join(&name), outbox.join(&taken)).is_err() {
            continue;
        }
        let raw = openat_regular_file_nofollow(&dir, &taken)
            .and_then(|file| read_open_file_bounded(file, MAX_REQUEST_BYTES));
        let _ = fs::remove_file(outbox.join(&taken));
        let request = raw
            .ok()
            .and_then(|raw| serde_json::from_slice::<Request>(&raw).ok());
        let is_id =
            |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        requests.extend(request.filter(|r| is_id(&r.id) && name == format!("{}.json", r.id)));
    }
    requests
}

pub(crate) fn send_reply(folder: &Path, reply: &Reply) -> Result<()> {
    let name = format!("{}.json", reply.id);
    write_inbox_file(&folder.join("inbox"), &name, &serde_json::to_vec(reply)?)?;
    Ok(())
}

impl KeeperLoop {
    /// Answers one request. Only a ledger that cannot be written is an error.
    pub(crate) fn answer(
        &mut self,
        bench: &mut BenchService,
        session: &str,
        request: Request,
        now: DateTime<Utc>,
    ) -> Result<Reply> {
        let asking = self.live.get(session).map(|l| l.session.clone());
        let asking = asking.ok_or_else(|| refused("this session has ended"))?;
        // The keeper gave the task out without the instrument: then there is none for this worker.
        let has_all = match &asking.task {
            Some(task) => !find_task(bench.ledger(), task)?.no_instrument,
            None => true,
        };
        let done = match (&asking.task, request.ask) {
            (_, Ask::Look { id }) => self.look(bench, id.as_deref(), has_all, now),
            (Some(task), Ask::Measure { id: None }) if has_all => self.measure_folder(bench, task),
            (Some(_), _) if has_all => {
                Err(refused("that is for the keeper; you have measure and look"))
            }
            (Some(_), _) => Err(refused("that is for the keeper; you have look")),
            (None, Ask::Measure { id }) => self.measure_named(bench, id),
            (
                None,
                Ask::Task {
                    text,
                    from,
                    model,
                    no_instrument,
                },
            ) => self.open_task(bench, text, from, model, no_instrument, now),
            (None, Ask::Stop { id, why }) if id.contains('.') || id == START => {
                self.stop_measure(bench, &id, &why)
            }
            (None, Ask::Stop { id, why }) => self.stop(bench, &id, why, now),
            (None, Ask::Instrument { text, drop: false }) => self.use_instrument(bench, text),
            (None, Ask::Instrument { text, drop: true }) => self.drop_instrument(bench, text),
            (None, Ask::Page { drop: false }) => self.put_page_online(bench),
            (None, Ask::Page { drop: true }) => self.drop_page(bench),
            (None, Ask::Say { text }) => tell_owner(bench, text),
            (None, Ask::Give { id, text }) => self.give(bench, &id, text),
            (None, Ask::Wait { minutes }) => self.wait(session, minutes, now),
            (None, Ask::Keeper { who }) => self.name_keeper(bench, session, who, now),
        };
        let mut reply = Reply::new(request.id, done);
        if asking.role == Role::Keeper {
            reply.text += &self.new_words(bench.ledger())?;
        }
        Ok(reply)
    }

    /// What the owner wrote since the keeper was last told, so that a long session hears it too.
    fn new_words(&mut self, l: &Ledger) -> Result<String> {
        let all = messages(l)?;
        let from = match &self.told {
            Some(told) => all.iter().position(|m| m.id == *told).map_or(0, |i| i + 1),
            None => 0,
        };
        let by_owner = |m: &&Message| m.who == Who::Owner;
        let new = all[from..].iter().filter(by_owner);
        let words = new.map(|m| format!("\nThe owner wrote: \"{}\"", m.text));
        let words = words.collect();
        self.told = last_of_owner(&all);
        Ok(words)
    }

    fn open_task(
        &self,
        bench: &mut BenchService,
        text: String,
        from: Option<String>,
        model: Option<String>,
        no_instrument: bool,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let ledger = bench.ledger();
        let from = match from {
            Some(id) => find_version(ledger, &id)?.id,
            None => match versions(ledger)?.as_slice() {
                [only] => only.id.clone(),
                _ => return Err(refused("say --from")),
            },
        };
        if let Some(model) = &model {
            self.check_who(model, now)?;
        }
        let task = Task {
            id: next_id(ledger, "t")?,
            state: TaskState::Open,
            text,
            from,
            model,
            no_instrument,
            said: None,
            why: None,
            at: DateTime::UNIX_EPOCH,
        };
        record(bench, "task.changed", &task)?;
        let waits = self.waits_for(&task, &self.config.tools.accounts()?, now);
        let waits = waits.map(|waits| format!("; it {waits}"));
        let (id, from) = (task.id, task.from);
        Ok(format!(
            "{id} is open, from {from}{}",
            waits.unwrap_or_default()
        ))
    }

    fn stop(
        &mut self,
        bench: &mut BenchService,
        id: &str,
        why: String,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let mut task = find_task(bench.ledger(), id)?;
        let worker = |l: &&crate::keeper_loop::Live| l.session.task.as_deref() == Some(id);
        let session = self
            .live
            .values()
            .find(worker)
            .map(|l| l.session.id.clone());
        match (task.state, session) {
            (TaskState::Ended | TaskState::Stopped, _) => {
                return Err(refused(&format!("{id} has already ended")));
            }
            (_, Some(session)) => {
                self.end_session(bench, &session, Over::Keeper(why), now)?;
            }
            (_, None) => {
                task.state = TaskState::Stopped;
                task.why = Some(why);
                record(bench, "task.changed", &task)?;
                self.clear(bench, id);
            }
        }
        Ok(match last_version(bench.ledger(), id)? {
            Some(kept) => format!("{id} is stopped; its work is kept as {}", kept.id),
            None => format!("{id} is stopped"),
        })
    }

    /// Puts a version into the owner's project. It ends nothing.
    fn give(&self, bench: &mut BenchService, id: &str, text: String) -> Result<String> {
        let id = named_version(bench.ledger(), id)?.id;
        // Named by the goal: what is given later for it stands beside it, with a number.
        let goal = load_charter(bench.ledger(), GOAL)?.1.goal.statement;
        let place = self
            .versions
            .hand_over(&id, &self.config.project, &goal)
            .map_err(|e| refused(&format!("{id} could not be given: {}", plain(e))))?;
        let (said, branch, folder) = match place {
            HandedOver::Branch(name) => (format!("{id} is on branch {name}"), Some(name), None),
            HandedOver::Folder(path) => (
                format!("{id} is in the folder {}", path.display()),
                None,
                Some(path),
            ),
        };
        let message = Message {
            id: next_id(bench.ledger(), "n")?,
            who: Who::Keeper,
            text,
            result: Some(id),
            branch,
            folder,
            at: DateTime::UNIX_EPOCH,
        };
        record(bench, "message.said", &message)?;
        Ok(said)
    }

    fn measure_named(&mut self, bench: &mut BenchService, id: Option<String>) -> Result<String> {
        let id = id.ok_or_else(|| refused("ask measure ID"))?;
        let Version { id, task, .. } = named_version(bench.ledger(), &id)?;
        let mut said = self.measure(bench, &id)?;
        let is_it = |t: &Task| t.id == task && t.state == TaskState::Running;
        if tasks(bench.ledger())?.iter().any(is_it) {
            said += &format!(
                "; you are not started for the result before {task} ends: \
                 ./ask wait 10m if you need it sooner"
            );
        }
        Ok(said)
    }

    /// The present state of a worker's folder, as a version of its own.
    fn measure_folder(&mut self, bench: &mut BenchService, task: &str) -> Result<String> {
        self.can_measure(bench)?;
        let id = self.keep(bench, task, None)?.id;
        self.measure(bench, &id)
    }

    fn wait(&mut self, session: &str, minutes: u64, now: DateTime<Utc>) -> Result<String> {
        let wait = i64::try_from(minutes).ok().and_then(Duration::try_minutes);
        let at = wait.and_then(|wait| now.checked_add_signed(wait));
        let (Some(at), Some(live)) = (at, self.live.get_mut(session)) else {
            return Err(refused(TIMES));
        };
        // Written with the end of the session: before that nothing is waited for.
        live.session.wake_at = Some(at);
        let at = at.with_timezone(&Local).format("%-d %b at %H:%M");
        Ok(format!(
            "you are started again on {at}, or earlier if something happens"
        ))
    }

    /// Who the keeper is from its next session on, for as long as nothing else is said.
    fn name_keeper(
        &mut self,
        bench: &mut BenchService,
        session: &str,
        who: String,
        now: DateTime<Utc>,
    ) -> Result<String> {
        self.check_who(&who, now)?;
        let live = self.live.get_mut(session);
        let live = live.ok_or_else(|| refused("this session has ended"))?;
        live.session.next_keeper = Some(who.clone());
        // At once: a session that is cut off has said it too.
        record(bench, "session.changed", &live.session)?;
        Ok(format!(
            "you are {who} from your next session on; while it cannot be used, any other account serves"
        ))
    }

    fn check_who(&self, who: &str, now: DateTime<Utc>) -> Result<()> {
        let want = Want::read(who).ok_or_else(|| {
            refused("say claude, codex, agy or an account of ./ask look, with /NAME for a model")
        })?;
        match pick(
            &self.config.tools.accounts()?,
            &self.running(),
            Some(&want),
            now,
        ) {
            Pick::Never(why) => Err(refused(&why)),
            _ => Ok(()),
        }
    }

    /// `has_all` is false for a worker that has no instrument: it does not hear of one.
    pub(crate) fn look(
        &self,
        bench: &BenchService,
        id: Option<&str>,
        has_all: bool,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let l = bench.ledger();
        match id {
            None => self.overview(l, has_all, now),
            Some("page") => self.look_at_page(bench),
            Some("instrument") if has_all => history(l, now),
            Some(id) if has_all && id.starts_with('o') => look_at_instrument(bench, id, now),
            Some(id) => look_at(l, id, has_all),
        }
    }

    fn overview(&self, l: &Ledger, has_all: bool, now: DateTime<Utc>) -> Result<String> {
        let accounts = self.config.tools.accounts()?;
        let mut out = String::from("accounts\n");
        for account in &accounts {
            out += &account_lines(account, now);
        }
        if has_all {
            out += &match instruments(l)?.last() {
                None => "no instrument is in use\n".to_string(),
                Some(o) => format!("instrument\n{}", instrument_line(o, now)),
            };
        }

        let (mut running, mut open, mut over) = (String::new(), String::new(), String::new());
        let sessions = sessions(l)?;
        for task in &tasks(l)? {
            let (id, text) = (&task.id, line(&task.text));
            let is_its = |s: &&hx_core::keeper::Session| {
                s.task.as_ref() == Some(id) && s.state == SessionState::Started
            };
            match (task.state, sessions.iter().rev().find(is_its)) {
                (TaskState::Ended, _) => {
                    let said = task.why.as_ref().or(task.said.as_ref());
                    over += &format!("  {id}  {}\n", line(said.unwrap_or(&task.text)));
                }
                (TaskState::Stopped, _) => {
                    let why = task.why.as_deref().unwrap_or_default();
                    over += &format!("  {id}  stopped: {}\n", line(why));
                }
                (TaskState::Running, Some(s)) => {
                    let minutes = (now - s.started_at).num_minutes().max(0);
                    let from = &task.from;
                    let account = &s.account;
                    running += &format!("  {id}  from {from}, {account}, {minutes} min: {text}\n");
                }
                _ => {
                    let waits = self.waits_for(task, &accounts, now);
                    let waits = waits.unwrap_or("starts next".to_string());
                    open += &format!("  {id}  {waits}: {text}\n");
                }
            }
        }
        let (mut waiting, mut measured) = (String::new(), String::new());
        for version in versions(l)?.iter().filter(|_| has_all) {
            let (id, last) = (&version.id, version.measures.last());
            let Some(m) = last else {
                continue;
            };
            let line = m.line();
            if m.end.is_some() {
                measured += &format!("  {id}  {line}\n");
            } else if self.call.as_ref().is_some_and(|c| c.version == *id) {
                running += &format!("  {id}  the instrument\n");
            } else if m.asked_at.is_some() {
                waiting += &format!("  {id}  {line}\n");
            } else {
                waiting += &format!("  {id}  is measured when its turn comes\n");
            }
        }
        for (name, lines) in [
            ("running", running),
            ("open", open),
            ("waiting", waiting),
            ("measured", measured),
            ("ended", over),
        ] {
            if !lines.is_empty() {
                out += &format!("{name}\n{lines}");
            }
        }
        Ok(out.trim_end().to_string())
    }

    /// `None` when an account is open for it.
    fn waits_for(&self, task: &Task, accounts: &[Account], now: DateTime<Utc>) -> Option<String> {
        let wanted = task.model.as_deref();
        let want = wanted.and_then(Want::read);
        let name = wanted.unwrap_or("an account");
        match pick(accounts, &self.running(), want.as_ref(), now) {
            Pick::Wait {
                until: Some(t),
                why,
            } => Some(format!("waits for {name} until {} ({why})", clock(t, now))),
            Pick::Wait { why, .. } | Pick::Never(why) => Some(format!("waits for {name} ({why})")),
            Pick::Use(_) => None,
        }
    }
}

fn tell_owner(bench: &mut BenchService, text: String) -> Result<String> {
    let message = Message {
        id: next_id(bench.ledger(), "n")?,
        who: Who::Keeper,
        text,
        result: None,
        branch: None,
        folder: None,
        at: DateTime::UNIX_EPOCH,
    };
    record(bench, "message.said", &message)?;
    Ok("said".to_string())
}

/// `t5.1`, or `t5` for the last version of that task.
fn named_version(l: &Ledger, id: &str) -> Result<Version> {
    match last_version(l, id)? {
        Some(last) => Ok(last),
        None => find_version(l, id),
    }
}

fn last_version(l: &Ledger, task: &str) -> Result<Option<Version>> {
    let all = versions(l)?.into_iter().rev();
    Ok(all.into_iter().find(|v| v.task == task))
}

fn look_at(l: &Ledger, id: &str, has_all: bool) -> Result<String> {
    let of_task = |v: &Version| v.task == id || v.id == id;
    let mut mine = versions(l)?;
    mine.retain(of_task);
    let mut out = String::new();
    if let Some(task) = tasks(l)?.into_iter().find(|t| t.id == id) {
        let state = match task.state {
            TaskState::Open => "open",
            TaskState::Running => "running",
            TaskState::Ended => "ended",
            TaskState::Stopped => "stopped",
        };
        out += &format!("{id}, from {}, {state}\n{}\n", task.from, task.text);
        if let Some(why) = &task.why {
            out += &format!("why it is {state}: {why}\n");
        }
        if let Some(said) = &task.said {
            out += &format!("its last words: {said}\n");
        }
    } else if mine.is_empty() {
        return Err(refused(&format!("there is no {id}")));
    }
    for version in &mine {
        let from = version.from.as_deref().unwrap_or("the project");
        out += &format!("version {}, from {from}\n", version.id);
        if !version.left_out.is_empty() {
            out += &format!("  left out: {}\n", version.left_out.join(", "));
        }
        for m in version.measures.iter().filter(|_| has_all) {
            out += &format!("  by {}, {}\n", m.instrument, measure_words(m));
        }
    }
    Ok(out.trim_end().to_string())
}

/// Every instrument and every time without one, the newest first.
fn history(l: &Ledger, now: DateTime<Utc>) -> Result<String> {
    let all = instruments(l)?;
    let lines: String = all.iter().rev().map(|o| instrument_line(o, now)).collect();
    if lines.is_empty() {
        return Ok("there was no instrument yet".to_string());
    }
    Ok(lines.trim_end().to_string())
}

fn instrument_line(o: &Instrument, now: DateTime<Utc>) -> String {
    let state = match o.state {
        InstrumentState::InUse => "",
        InstrumentState::Dropped => "none in use: ",
    };
    format!(
        "  {}  since {}: {state}{}\n",
        o.id,
        clock(o.at, now),
        line(&o.text)
    )
}

fn look_at_instrument(bench: &BenchService, id: &str, now: DateTime<Utc>) -> Result<String> {
    let found = instruments(bench.ledger())?
        .into_iter()
        .find(|o| o.id == id);
    let o = found.ok_or_else(|| refused(&format!("there is no {id}")))?;
    let mut out = format!("{id}, since {}\n{}", clock(o.at, now), o.text);
    if o.state == InstrumentState::InUse {
        out += &format!("\nits files: {}", instrument_dir(bench, id).display());
    }
    Ok(out)
}

/// All that a record holds of it.
fn measure_words(m: &Measure) -> String {
    let end = m.end.as_deref().unwrap_or(match m.asked_at {
        Some(_) => "not yet",
        None => "is being measured",
    });
    match &m.result {
        Some(result) => format!("{end}:\n{result}"),
        None => end.to_string(),
    }
}

/// One line for the account, and one for each model that is closed on it.
fn account_lines(account: &Account, now: DateTime<Utc>) -> String {
    let (id, limits) = (&account.id, &account.limits);
    if !account.signed_in {
        return format!("  {id}  signed out\n");
    }
    if limits.is_paid {
        return format!("  {id}  not used: paid extra usage is on\n");
    }
    let closed = limits.closed.iter().filter(|(_, c)| c.until > now);
    let mut lines = String::new();
    let mut is_closed = false;
    for (model, c) in closed {
        is_closed |= model.is_empty();
        let name = match model.as_str() {
            "" => id.clone(),
            model => format!("{id} for {model}"),
        };
        lines += &format!(
            "  {name}  closed until {}: {}\n",
            clock(c.until, now),
            c.why
        );
    }
    if is_closed {
        return lines;
    }
    let resets_at = limits.resets_at.filter(|t| *t > now);
    let used = match limits.used {
        // After the reset the last reading says nothing any more.
        Some(used) if limits.resets_at.is_none() || resets_at.is_some() => {
            format!("{:.0} % used", used * 100.0)
        }
        _ => "not known how much is used".to_string(),
    };
    let resets = resets_at.map(|t| format!(", resets {}", clock(t, now)));
    format!("  {id}  {used}{}\n{lines}", resets.unwrap_or_default())
}

/// The time of day, with the day when it is not today.
pub fn clock(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let (at, now) = (at.with_timezone(&Local), now.with_timezone(&Local));
    let is_today = at.date_naive() == now.date_naive();
    at.format(if is_today { "%H:%M" } else { "%-d %b %H:%M" })
        .to_string()
}

/// The first line of a text, not too long.
fn line(text: &str) -> &str {
    let first = text.trim().lines().next().unwrap_or_default();
    truncate_str_chars(first, LINE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: StdDuration = StdDuration::from_millis(60);

    /// Without an answer the request is taken back; one that hx has taken may still be answered.
    #[test]
    fn without_an_answer_the_request_is_taken_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let line = ["look".to_string()];
        assert_eq!(client_within(tmp.path(), &line, SHORT, SHORT), 3);
        assert_eq!(take_requests(tmp.path()), []);

        let folder = tmp.path().to_path_buf();
        let hx = std::thread::spawn(move || loop {
            if let [request] = &take_requests(&folder)[..] {
                std::thread::sleep(SHORT * 3);
                let reply = Reply {
                    id: request.id.clone(),
                    ok: true,
                    text: "late".to_string(),
                };
                return send_reply(&folder, &reply).unwrap();
            }
        });
        let long = StdDuration::from_secs(20);
        assert_eq!(client_within(tmp.path(), &line, SHORT, long), 0);
        hx.join().unwrap();
    }
}
