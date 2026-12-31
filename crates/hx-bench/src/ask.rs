//! `./ask`: what the keeper and the workers may ask of hx
//! (`docs/spec/keeper.md`).
//!
//! A session, or a program of an instrument, writes a file into its `outbox/` and
//! waits for one in its `inbox/`. It needs no secret and no network, and the supervisor alone writes
//! the ledger.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Local, Utc};
use hx_adapters::accounts::{
    note_limits, percent_left, pick, Account, Model, Pick, Want, Window, FIVE_HOURS, PLAN_ENDS,
};
use hx_adapters::types::{QuotaProbeRow, OF_MODEL, OF_OTHERS};
use hx_adapters::AdapterError;
use hx_core::keeper::{
    calls, in_use, instruments, is_draft, messages, next_id, sessions, talk, tasks, versions,
    wakes, Call, Course, Instrument, InstrumentState, Message, Role, Session, SessionState, Status,
    Task, TaskState, Version, Who, FAILED, LINE_MAX_CHARS,
};
use hx_core::Ledger;
use serde::{Deserialize, Serialize};

use crate::calls::{by_end, call_desk, call_dir, find_call, Awaited, Waiting};
use crate::common::{atomic_write_bytes, plain, read_small_file, truncate_str_chars, Result};
use crate::control::withdraw;
use crate::instrument::{data_dir, instrument_dir, last_bytes};
use crate::keeper_loop::{
    find_task, find_version, fresh_dir, last_of_owner, record, refused, what_they_said,
    write_program, KeeperLoop, Over,
};
use crate::keeper_prompt::about_images;
use crate::leftovers::is_alive;
use crate::notices::Need;
use crate::records::Records;
use crate::versions::HandedOver;

const MAX_REQUEST_BYTES: u64 = 256 * 1024;
/// How long a session waits for its answer.
const ANSWER_WAIT: StdDuration = StdDuration::from_secs(60);
/// The most of a text that one line of `look` shows.
const LINE_BYTES: usize = 100;
/// The most of a worker's last words there: their first line alone is often a heading or "Done.".
const SAID_BYTES: usize = 200;
/// How many ended tasks and how many ended calls `look` shows, and how many calls `look` with a name.
const MOST_ENDED: usize = 20;
const CALLS_OF_ONE: usize = 50;
/// When nobody has said anything in a talk for this long, the keeper stops waiting. PROPOSED.
const QUIET: Duration = Duration::minutes(30);
const NOBODY_WROTE: &str =
    "nobody has written for 30 minutes: bring notes.md up to date and end. You are started again when \
     they write";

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
        name: String,
        text: String,
        #[serde(default)]
        drop: bool,
    },
    Run(Run),
    Say {
        text: String,
        /// Left out when it is not so: an engine from before an update knows no such field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        needs_answer: bool,
    },
    /// Where the goal stands. An empty text takes it away.
    Status {
        text: String,
    },
    Give {
        id: String,
        text: String,
    },
    Wait {
        minutes: u64,
    },
    /// Answered when that call has ended.
    WaitFor {
        id: String,
    },
    /// Answered when the owner has written. Only while the goal is worked out.
    WaitOwner,
    Keeper {
        who: String,
    },
    /// Only a program of an instrument says this.
    Wake {
        text: String,
    },
}

/// One call of an instrument.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub name: String,
    /// The version that it gets a copy of; `.` is the folder of the worker who asks.
    pub version: Option<String>,
    /// What its program reads. The client fills it in from its own standard input.
    pub stdin: Option<String>,
    pub args: Vec<String>,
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

const USAGE: [(&str, &str); 11] = [
    ("look", "ask look [ID or NAME]"),
    (
        "task",
        "ask task \"...\" [--from ID] [--model claude|codex|agy|ACCOUNT[/NAME][@EFFORT]] [--no-instrument]",
    ),
    ("stop", "ask stop ID \"why\""),
    (
        "instrument",
        "ask instrument NAME \"what it is\", or ask instrument NAME --drop \"why\"",
    ),
    ("run", "ask run [--version ID] [--stdin] NAME [ARG...]"),
    ("say", "ask say [--needs-answer] \"...\""),
    ("status", "ask status \"...\""),
    ("give", "ask give ID \"...\""),
    (
        "wait",
        "ask wait c7, or ask wait 30m, 12h or 3d, or ask wait owner",
    ),
    ("keeper", "ask keeper ACCOUNT[/NAME][@EFFORT]"),
    ("wake", "ask wake \"...\""),
];

/// The error is the usage of that verb.
pub fn parse(args: &[String]) -> std::result::Result<Ask, String> {
    let verb = args.first().map(String::as_str).unwrap_or_default();
    let Some((_, usage)) = USAGE.iter().find(|(name, _)| *name == verb) else {
        return Err(USAGE.map(|(_, usage)| usage).join("\n"));
    };
    let ask = match verb {
        "run" => parse_run(&args[1..]),
        _ => parse_verb(verb, &args[1..]),
    };
    ask.ok_or_else(|| usage.to_string())
}

/// What stands after the name belongs to the program, whatever it looks like.
fn parse_run(args: &[String]) -> Option<Ask> {
    let (mut version, mut stdin) = (None, None);
    let mut args = args.iter();
    let name = loop {
        match args.next()?.as_str() {
            "--version" => version = Some(id_of(args.next()?)),
            "--stdin" => stdin = Some(String::new()),
            word if word.is_empty() || word.starts_with('-') => return None,
            word => break word.to_string(),
        }
    };
    let args = args.cloned().collect();
    Some(Ask::Run(Run {
        name,
        version,
        stdin,
        args,
    }))
}

fn parse_verb(verb: &str, args: &[String]) -> Option<Ask> {
    let mut words = Vec::new();
    let (mut from, mut model) = (None, None);
    let (mut no_instrument, mut drop, mut needs_answer) = (false, false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let option = match (verb, arg.as_str()) {
            ("task", "--from") => &mut from,
            ("task", "--model") => &mut model,
            ("task", "--no-instrument") => {
                no_instrument = true;
                continue;
            }
            ("instrument", "--drop") => {
                drop = true;
                continue;
            }
            ("say", "--needs-answer") => {
                needs_answer = true;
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
    if verb != "status" && words.iter().any(String::is_empty) {
        return None;
    }
    let mut words = words.into_iter();
    let first = words.next();
    let id = first.as_deref().map(id_of);
    let ask = match verb {
        "look" => Ask::Look { id },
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
        "instrument" => Ask::Instrument {
            name: first?,
            text: words.next()?,
            drop,
        },
        "say" => Ask::Say {
            text: first?,
            needs_answer,
        },
        "status" => Ask::Status { text: first? },
        "keeper" => Ask::Keeper { who: first? },
        "give" => Ask::Give {
            id: id?,
            text: words.next()?,
        },
        "wake" => Ask::Wake { text: first? },
        _ if first.as_deref().is_some_and(is_call) => Ask::WaitFor { id: id? },
        _ if first.as_deref() == Some("owner") => Ask::WaitOwner,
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

fn is_call(word: &str) -> bool {
    let number = word.strip_prefix('c').unwrap_or_default();
    !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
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

/// Sends a request from `folder` and prints the reply: 0 yes, 1 no, 3 no answer. hx has 60 s to take
/// a request. One that it has taken is waited for.
pub fn client(folder: &Path, args: &[String]) -> i32 {
    client_within(folder, args, ANSWER_WAIT)
}

fn client_within(folder: &Path, args: &[String], wait: StdDuration) -> i32 {
    let mut ask = match parse(args) {
        Ok(ask) => ask,
        Err(usage) => return say(&usage, 1),
    };
    if let Ask::Run(Run {
        stdin: Some(input), ..
    }) = &mut ask
    {
        if let Err(e) = std::io::stdin().read_to_string(input) {
            let words = format!("{e}: write it into a file and name the file");
            return say(&words, 1);
        }
    }
    match exchange(folder, ask, wait) {
        Ok(Some(reply)) => {
            if print(&reply.text) {
                // So hx knows that somebody was there to read it.
                let _ = fs::remove_file(answer_file(folder, &reply.id));
            }
            i32::from(!reply.ok)
        }
        Ok(None) => say("no answer yet: hx may be stopped. Try once more.", 3),
        Err(e) => say(&plain(e), 1),
    }
}

fn say(text: &str, code: i32) -> i32 {
    print(text);
    code
}

/// `false`, without a panic, when nobody reads it.
fn print(text: &str) -> bool {
    text.is_empty() || writeln!(std::io::stdout(), "{text}").is_ok()
}

fn exchange(folder: &Path, ask: Ask, wait: StdDuration) -> Result<Option<Reply>> {
    let millis = Utc::now().timestamp_millis();
    let id = format!("{millis}-{}", std::process::id());
    let name = format!("{id}.json");
    let request = Request {
        id: id.clone(),
        ask,
    };
    let request = serde_json::to_vec(&request)?;
    if request.len() as u64 > MAX_REQUEST_BYTES {
        return Err(refused(
            "that is too long: write it into a file and name the file",
        ));
    }
    let outbox = folder.join("outbox").join(&name);
    let inbox = answer_file(folder, &id);
    atomic_write_bytes(&outbox, &request)?;
    if let Some(reply) = await_reply(&inbox, wait) {
        return Ok(Some(reply));
    }
    // Whoever renames the file decides: here nothing was done, there an answer comes.
    if withdraw(&outbox) {
        return Ok(None);
    }
    // hx leaves this for as long as it holds the request. One that has broken off does not.
    let held = taken_file(folder, &id);
    while held.exists() {
        if let Some(reply) = await_reply(&inbox, StdDuration::from_secs(1)) {
            return Ok(Some(reply));
        }
    }
    // The answer comes before that file goes.
    Ok(await_reply(&inbox, StdDuration::ZERO))
}

/// It is there until `./ask` has printed the answer.
fn answer_file(folder: &Path, id: &str) -> PathBuf {
    folder.join("inbox").join(format!("{id}.json"))
}

fn taken_file(folder: &Path, id: &str) -> PathBuf {
    folder.join("outbox").join(format!("{id}.json.taken"))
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

/// Makes the request box of a session or a program, and its `ask`.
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
         exec \"{program}\" \"$here\" \"$@\"\n"
    );
    write_program(&folder.join("ask"), &script)
}

/// Takes the requests out of a box, oldest first. One that cannot be read is deleted. The file of
/// any other stays until [`send_reply`]: so its client knows that hx holds it, and asks no second
/// time for what is done already.
pub(crate) fn take_requests(folder: &Path) -> Vec<Request> {
    let outbox = folder.join("outbox");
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
        let raw = read_small_file(&outbox.join(&taken), MAX_REQUEST_BYTES);
        let request = raw
            .ok()
            .and_then(|raw| serde_json::from_slice::<Request>(&raw).ok());
        let is_id =
            |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        let request = request.filter(|r| is_id(&r.id) && name == format!("{}.json", r.id));
        if request.is_none() {
            let _ = fs::remove_file(outbox.join(&taken));
        }
        requests.extend(request);
    }
    requests
}

/// The id of a request ends with the number of the `./ask` that waits for its answer.
fn is_client_there(request: &str) -> bool {
    let number = request.rsplit('-').next().and_then(|n| n.parse().ok());
    number.is_some_and(is_alive)
}

pub(crate) fn was_printed(folder: &Path, request: &str) -> bool {
    !answer_file(folder, request).exists()
}

pub(crate) fn send_reply(folder: &Path, reply: &Reply) -> Result<()> {
    let sent = atomic_write_bytes(&answer_file(folder, &reply.id), &serde_json::to_vec(reply)?);
    let _ = fs::remove_file(taken_file(folder, &reply.id));
    sent
}

impl KeeperLoop {
    /// What one request is answered. `None`: later.
    pub(crate) fn answer(
        &mut self,
        records: &mut Records,
        session: &str,
        request: &str,
        ask: Ask,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        let asking = self.live.get(session).map(|l| l.session.task.clone());
        let task = asking.ok_or_else(|| refused("this session has ended"))?;
        let task = task.as_deref();
        // The keeper gave the task out without the instruments: then there is none for this worker.
        let has_all = match task {
            Some(task) => !find_task(records.ledger(), task)?.no_instrument,
            None => true,
        };
        let is_for_all = match &ask {
            Ask::Look { .. } | Ask::Wake { .. } => true,
            Ask::Instrument { drop, .. } => has_all && !drop,
            Ask::Run(_) | Ask::WaitFor { .. } => has_all,
            Ask::Stop { id, .. } => has_all && is_call(id),
            _ => false,
        };
        if task.is_some() && !is_for_all {
            return Err(refused(match has_all {
                true => {
                    "that is for the keeper; you have look, run, wait c7, stop c7 for a call of \
                     yours, and instrument without --drop"
                }
                false => "that is for the keeper; you have look",
            }));
        }
        let talks = matches!(
            ask,
            Ask::Look { .. }
                | Ask::Say { .. }
                | Ask::Wait { .. }
                | Ask::WaitFor { .. }
                | Ask::WaitOwner
                | Ask::Keeper { .. }
        );
        let is_draft = is_draft(records.ledger())?;
        // A call from before the owner opened the goal again can still run.
        let has_begun = is_draft && Course::of(records.ledger())?.has_begun();
        let ends_call = has_begun && matches!(&ask, Ask::Stop { id, .. } if is_call(id));
        if is_draft && !talks && !ends_call {
            return Err(refused(match has_begun {
                false => {
                    "the work has not begun: until the owner types /start you only talk, with look, \
                     say, wait and keeper"
                }
                true => {
                    "the work is stopped: until the owner types /start you only talk, with look, \
                     say, wait, keeper, and stop c7 for a call that runs"
                }
            }));
        }
        if let Ask::Look { id: Some(id) } = &ask {
            if let Some(account) = self.find_account(records, id, has_all)? {
                self.look_at_account(records, session, request, account, now)?;
                return Ok(None);
            }
        }
        let done = match ask {
            Ask::Look { id } => {
                if let Some(id) = &id {
                    self.note_shown(records, session, request, id)?;
                }
                self.look(records, id.as_deref(), has_all, now)
            }
            Ask::Task {
                text,
                from,
                model,
                no_instrument,
            } => self.open_task(records, text, from, model, no_instrument, now),
            Ask::Stop { id, why } if is_call(&id) => self.stop_call(records, task, &id, &why, now),
            Ask::Stop { id, why } => self.stop(records, &id, why, now),
            Ask::Instrument { name, text, drop } => match drop {
                true => self.drop_instrument(records, name, text),
                false => self.use_instrument(records, task, name, text),
            },
            Ask::Run(run) => self.run(records, task, run, now),
            Ask::Say { text, needs_answer } => {
                let said = tell_owner(records, text)?;
                if needs_answer {
                    self.notices.needs(Need::Answer);
                }
                Ok(said)
            }
            Ask::Give { id, text } => {
                let said = self.give(records, &id, text)?;
                self.notices.needs(Need::Result);
                Ok(said)
            }
            Ask::Status { text } => say_status(records, &text),
            Ask::Wait { minutes } => self.wait(session, minutes, now),
            Ask::WaitFor { id } => {
                if find_call(records.ledger(), &id)?.end.is_none() {
                    self.waits.push(Waiting {
                        session: session.to_string(),
                        request: request.to_string(),
                        of: Awaited::Call(id),
                    });
                    return Ok(None);
                }
                self.note_shown(records, session, request, &id)?;
                self.look(records, Some(&id), has_all, now)
            }
            Ask::WaitOwner if is_draft => {
                self.waits.push(Waiting {
                    session: session.to_string(),
                    request: request.to_string(),
                    of: Awaited::Owner,
                });
                return Ok(None);
            }
            Ask::WaitOwner => Err(refused(
                "the work has begun, and while you wait you hear of nothing else: end instead, and \
                 you are started again when the owner writes",
            )),
            Ask::Keeper { who } => self.name_keeper(records, session, who, now),
            Ask::Wake { .. } => Err(refused("wake is for the programs of an instrument")),
        };
        done.map(Some)
    }

    /// Remembers which ends an answer that is given at once tells about `id`. They are told again
    /// unless `./ask` has printed it. A list of all does not count: who reads one line of it may not
    /// see the others. Nor does an answer that comes later: nobody may be there to read it.
    fn note_shown(
        &mut self,
        records: &Records,
        session: &str,
        request: &str,
        id: &str,
    ) -> Result<()> {
        let l = records.ledger();
        let mut ids = Vec::new();
        if is_call(id) {
            let spoke = wakes(l)?.into_iter();
            let spoke = spoke.filter(|k| k.call.as_deref() == Some(id));
            ids.extend(spoke.map(|k| k.id));
        }
        let is_over = |t: &Task| t.id == id && t.state == TaskState::Ended;
        let is_task = tasks(l)?.iter().any(is_over);
        ids.extend(is_task.then(|| id.to_string()));
        let is_shown = |c: &Call| c.id == id || (is_task && c.task.as_deref() == Some(id));
        let ended = calls(l)?.into_iter().filter(|c| c.end.is_some());
        ids.extend(ended.filter(is_shown).map(|c| c.id));
        if let Some(live) = self.live.get_mut(session) {
            live.shown.push((request.to_string(), ids));
        }
        Ok(())
    }

    /// `id` as an account, unless an instrument has that name.
    pub(crate) fn find_account(
        &self,
        records: &Records,
        id: &str,
        has_all: bool,
    ) -> Result<Option<Account>> {
        let mut found = self.config.tools.accounts()?.into_iter();
        let found = found.find(|a| a.id == id);
        let is_taken = has_all && instruments(records.ledger())?.iter().any(|o| o.name == id);
        Ok(found.filter(|_| !is_taken))
    }

    /// The answer comes later, with what the owner has said up to now. It is said again with the
    /// next one, because nobody may be there to read this one.
    fn look_at_account(
        &self,
        records: &Records,
        session: &str,
        request: &str,
        account: Account,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let Some(live) = self.live.get(session) else {
            return Ok(());
        };
        let mut more = String::new();
        if live.session.role == Role::Keeper && !is_draft(records.ledger())? {
            let all = messages(records.ledger())?;
            more = new_words(records.home_dir(), &self.unheard(session, &all), false);
        }
        self.ask_models(&live.folder, request.to_string(), account, more, now);
        Ok(())
    }

    /// Answers with how much of an account is left right now, what it has of the owner's and what it
    /// offers, and with `more` behind it. Its tool may take half a minute for each: hx goes on meanwhile.
    pub(crate) fn ask_models(
        &self,
        folder: &Path,
        request: String,
        account: Account,
        more: String,
        now: DateTime<Utc>,
    ) {
        let (tools, folder) = (self.config.tools.clone(), folder.to_path_buf());
        let at_work = self.running().get(&account.id).copied().unwrap_or_default();
        std::thread::spawn(move || {
            let asked = tools.adapter(&account, None).and_then(|a| a.probe_quota());
            // A tool can answer without a number, and the last one stays.
            let says_it = |row: &QuotaProbeRow| {
                let beside = [OF_OTHERS, OF_MODEL];
                row.used_fraction.is_some() && !beside.iter().any(|b| row.window.starts_with(b))
            };
            let is_new = asked.as_ref().is_ok_and(|rows| rows.iter().any(says_it));
            let noted = asked.and_then(|answer| {
                tools.change_of(&account, &mut |a| note_limits(a, &answer, now))
            });
            let is_old = match is_new && noted.is_ok() {
                true => "",
                false => "  its tool did not say how much is left now: a number here is the last reading\n",
            };
            let used = account_lines(&noted.unwrap_or(account.clone()), at_work, now);
            let setup = match account.already_here {
                true => "all that the owner set up here, their connectors too",
                false => "the owner's instructions and skills, but not their connectors",
            };
            let models = model_lines(tools.models(&account));
            let text = format!("account\n{used}{is_old}  it has {setup}\n{models}{more}");
            // Else the one who asked has ended, and its folder may be gone.
            if taken_file(&folder, &request).exists() {
                let _ = send_reply(&folder, &Reply::new(request, Ok(text)));
            }
        });
    }

    /// Sends an answer to a session. Only a ledger that cannot be read is an error. When it is late
    /// its client may be gone: then the next answer brings the owner's words once more.
    pub(crate) fn reply(
        &mut self,
        records: &Records,
        session: &str,
        request: String,
        done: Result<String>,
        is_late: bool,
    ) -> Result<()> {
        let Some(live) = self.live.get(session) else {
            return Ok(());
        };
        let (folder, role) = (live.folder.clone(), live.session.role);
        let mut reply = Reply::new(request, done);
        let mut heard = Vec::new();
        let is_draft = is_draft(records.ledger())?;
        // In a talk only `wait owner` brings the words, and that answer is always a late one. A command
        // can say something and then wait: what the first answer brings is read when the wait is over.
        if role == Role::Keeper && (is_late || !is_draft) {
            let all = messages(records.ledger())?;
            let new = self.unheard(session, &all);
            let words = new_words(records.home_dir(), &new, is_draft);
            reply.text += match reply.text.is_empty() {
                true => words.trim_start(),
                false => &words,
            };
            // There what it has read is heard: else the next one would answer it once more.
            if let Some(last) = new.last().filter(|_| is_draft) {
                self.keep_notes_before(records, session, last.at);
                heard = new.iter().map(|m| m.id.clone()).collect();
            }
            if !is_late {
                self.told = last_of_owner(&all);
            }
        }
        let is_sent = send_reply(&folder, &reply).is_ok();
        if let Some(live) = self.live.get_mut(session) {
            match is_sent {
                true if heard.is_empty() => {}
                true => live.shown.push((reply.id, heard)),
                // A session that broke its own inbox does not hear the answer.
                false => live.shown.retain(|(request, _)| *request != reply.id),
            }
        }
        Ok(())
    }

    /// What the owner wrote since the keeper was last told, so that a long session hears it too. An
    /// answer that came late counts once it was read.
    pub(crate) fn unheard<'a>(&self, session: &str, all: &'a [Message]) -> Vec<&'a Message> {
        let new = all[self.heard_until(session, all)..].iter();
        new.filter(|m| m.who == Who::Owner).collect()
    }

    /// How many of these messages the session knows.
    pub(crate) fn heard_until(&self, session: &str, all: &[Message]) -> usize {
        let after = |id: &String| all.iter().position(|m| m.id == *id).map(|at| at + 1);
        let read = self.live.get(session).into_iter().flat_map(|live| {
            let shown = live.shown.iter();
            let shown = shown.filter(|(request, _)| was_printed(&live.folder, request));
            shown.flat_map(|(_, ids)| ids)
        });
        read.chain(&self.told).filter_map(after).max().unwrap_or(0)
    }

    /// Whether the session waits for words of the owner: it is their turn then.
    pub(crate) fn waits_for_owner(&self, session: &str) -> bool {
        let is_it = |w: &Waiting| w.session == session && w.of == Awaited::Owner;
        self.waits.iter().any(is_it)
    }

    /// Answers whoever waits for the owner, when they have written or nobody has for a while.
    pub(crate) fn answer_owner_waits(
        &mut self,
        records: &mut Records,
        now: DateTime<Utc>,
    ) -> Result<()> {
        // When its tool has broken the command off, the session goes on, and it is not their turn.
        let is_held = |w: &Waiting| w.of != Awaited::Owner || is_client_there(&w.request);
        self.waits.retain(is_held);
        self.end_replaced(records, now)?;
        if !self.waits.iter().any(|w| w.of == Awaited::Owner) {
            return Ok(());
        }
        let l = records.ledger();
        let all = messages(l)?;
        let began = sessions(l)?.into_iter().rev();
        let began = began
            .filter(|s| s.role == Role::Keeper)
            .map(|s| s.started_at);
        let last = began.take(1).chain(all.last().map(|m| m.at)).max();
        let is_quiet = last.is_none_or(|last| now - last >= QUIET);
        let waits = std::mem::take(&mut self.waits);
        for wait in waits {
            let is_new = |session: &str| !self.unheard(session, &all).is_empty();
            let words = match wait.of {
                Awaited::Owner if is_new(&wait.session) => "",
                Awaited::Owner if is_quiet => NOBODY_WROTE,
                _ => {
                    self.waits.push(wait);
                    continue;
                }
            };
            self.reply(
                records,
                &wait.session,
                wait.request,
                Ok(words.to_string()),
                true,
            )?;
        }
        Ok(())
    }

    fn open_task(
        &self,
        records: &mut Records,
        text: String,
        from: Option<String>,
        model: Option<String>,
        no_instrument: bool,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let ledger = records.ledger();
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
        record(records, "task.changed", &task)?;
        let waits = self.waits_for(&task, &self.config.tools.accounts()?, now);
        let waits = match self.is_finishing {
            true => Some("; it waits until the owner lets the goal go on".to_string()),
            false => waits.map(|waits| format!("; it {waits}")),
        };
        let (id, from) = (task.id, task.from);
        Ok(format!(
            "{id} is open, from {from}{}",
            waits.unwrap_or_default()
        ))
    }

    fn stop(
        &mut self,
        records: &mut Records,
        id: &str,
        why: String,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let mut task = find_task(records.ledger(), id)?;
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
                self.end_session(records, &session, Over::Keeper(why), now)?;
            }
            (_, None) => {
                task.state = TaskState::Stopped;
                task.why = Some(why);
                record(records, "task.changed", &task)?;
                self.clear(records, id);
            }
        }
        Ok(match last_version(records.ledger(), id)? {
            Some(kept) => format!("{id} is stopped; its work is kept as {}", kept.id),
            None => format!("{id} is stopped"),
        })
    }

    /// Puts a version into the owner's project. It ends nothing.
    fn give(&self, records: &mut Records, id: &str, text: String) -> Result<String> {
        let id = named_version(records.ledger(), id)?.id;
        // Named by the goal: what is given later for it stands beside it, with a number.
        let goal = talk(records.ledger())?.goal;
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
            id: next_id(records.ledger(), "n")?,
            who: Who::Keeper,
            text,
            result: Some(id),
            branch,
            folder,
            instead_of: None,
            at: DateTime::UNIX_EPOCH,
        };
        record(records, "message.said", &message)?;
        Ok(said)
    }

    fn wait(&mut self, session: &str, minutes: u64, now: DateTime<Utc>) -> Result<String> {
        let wait = i64::try_from(minutes).ok().and_then(Duration::try_minutes);
        let at = wait.and_then(|wait| now.checked_add_signed(wait));
        let (Some(at), Some(live)) = (at, self.live.get_mut(session)) else {
            return Err(refused("that time is too long"));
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
        records: &mut Records,
        session: &str,
        who: String,
        now: DateTime<Utc>,
    ) -> Result<String> {
        self.check_who(&who, now)?;
        let live = self.live.get_mut(session);
        let live = live.ok_or_else(|| refused("this session has ended"))?;
        live.session.next_keeper = Some(who.clone());
        live.session.named_at = Some(now);
        // At once: a session that is cut off has said it too.
        record(records, "session.changed", &live.session)?;
        Ok(format!(
            "you are {who} from your next session on; while it cannot be used, also when it fails, there is no keeper until it can be or the owner picks another"
        ))
    }

    fn check_who(&self, who: &str, now: DateTime<Utc>) -> Result<()> {
        let want = Want::read(who).ok_or_else(|| {
            refused(
                "say claude, codex, agy or an account of ./ask look, with /NAME for a model and \
                 @EFFORT after it",
            )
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
        records: &Records,
        id: Option<&str>,
        has_all: bool,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let l = records.ledger();
        let Some(id) = id else {
            return self.overview(records, has_all, now);
        };
        if has_all && is_call(id) {
            return look_at_call(records, &find_call(l, id)?, now);
        }
        let mut sets = instruments(l)?;
        sets.retain(|o| has_all && (o.name == id || o.id == id));
        match sets.last() {
            Some(set) if set.id == id => Ok(look_at_set(records, set, now)),
            Some(_) => self.look_at_instrument(records, &sets, now),
            None => self.look_at(records, id, has_all),
        }
    }

    /// How much of each account is left, when it resets, and how many of this goal work with it.
    pub(crate) fn how_they_stand(&self, accounts: &[Account], now: DateTime<Utc>) -> String {
        let running = self.running();
        let at_work = |a: &Account| running.get(&a.id).copied().unwrap_or_default();
        let lines = accounts.iter().map(|a| account_lines(a, at_work(a), now));
        lines.collect()
    }

    fn overview(&self, records: &Records, has_all: bool, now: DateTime<Utc>) -> Result<String> {
        let l = records.ledger();
        let accounts = self.config.tools.accounts()?;
        let mut out = format!("accounts\n{}", self.how_they_stand(&accounts, now));
        if has_all {
            let all = instruments(l)?;
            let lines = in_use(&all).into_iter().map(|set| {
                let state = self.service_state(records, set);
                let state = state.map(|s| format!(", {s}")).unwrap_or_default();
                let (name, id) = (&set.name, &set.id);
                let (since, by) = (clock(set.at, now), by_whom(set));
                format!(
                    "  {name}  {id}, since {since}{by}{state}: {}\n",
                    line(&set.text)
                )
            });
            out += &match lines.collect::<String>() {
                none if none.is_empty() => "no instrument is in use\n".to_string(),
                lines => format!("instruments\n{lines}"),
            };
        }

        let (mut running, mut open, mut over) = (String::new(), String::new(), Vec::new());
        let sessions = sessions(l)?;
        let mut all = tasks(l)?;
        all.sort_by_key(|t| {
            matches!(t.state, TaskState::Ended | TaskState::Stopped).then_some(t.at)
        });
        for task in &all {
            let (id, text) = (&task.id, line(&task.text));
            let is_its =
                |s: &&Session| s.task.as_ref() == Some(id) && s.state == SessionState::Started;
            match (task.state, sessions.iter().rev().find(is_its)) {
                (TaskState::Ended, _) => {
                    let said = match task.why.as_ref().or(task.said.as_ref()) {
                        Some(said) => start_of(said),
                        None => format!("said nothing; its task was: {text}"),
                    };
                    over.push(format!("  {id}  {said}\n"));
                }
                (TaskState::Stopped, _) => {
                    let why = task.why.as_deref().unwrap_or_default();
                    over.push(format!("  {id}  stopped: {}\n", line(why)));
                }
                (TaskState::Running, Some(s)) => {
                    let minutes = minutes_since(s.started_at, now);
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
        let mut ended = String::new();
        if has_all {
            let calls = calls(l)?;
            for c in calls.iter().filter(|c| c.end.is_none()) {
                let minutes = minutes_since(c.started_at, now);
                running += &format!("  {}  {}, by {}, {minutes} min\n", c.id, c.what(), whose(c));
            }
            ended = call_lines(&by_end(calls), MOST_ENDED);
        }
        for (name, lines) in [
            ("running", running),
            ("open", open),
            ("calls ended", ended),
            ("ended", newest(&over, MOST_ENDED)),
        ] {
            if !lines.is_empty() {
                out += &format!("{name}\n{lines}");
            }
        }
        Ok(out.trim_end().to_string())
    }

    /// `history` has the sets of one name.
    fn look_at_instrument(
        &self,
        records: &Records,
        history: &[Instrument],
        now: DateTime<Utc>,
    ) -> Result<String> {
        let mut out = String::new();
        let mut name = "";
        if let Some(set) = history.last() {
            name = &set.name;
            out = look_at_set(records, set, now);
            let data = data_dir(&self.config, name);
            out += &format!("\nits data: {}\n", data.display());
            if set.state == InstrumentState::InUse {
                let service = self.look_at_service(records, set)?;
                out += &service.map(|s| format!("{s}\n")).unwrap_or_default();
            }
        }
        out += "history\n";
        for set in history.iter().rev() {
            let (state, since, by) = (state_of(set), clock(set.at, now), by_whom(set));
            out += &format!("  {}  {state} {since}{by}: {}\n", set.id, line(&set.text));
        }
        let mut its = calls(records.ledger())?;
        its.retain(|c| c.instrument == name);
        if !its.is_empty() {
            out += &format!("calls\n{}", call_lines(&its, CALLS_OF_ONE));
        }
        Ok(out.trim_end().to_string())
    }

    /// A task, or a version.
    fn look_at(&self, records: &Records, id: &str, has_all: bool) -> Result<String> {
        let l = records.ledger();
        let of_task = |v: &Version| v.task == id || v.id == id;
        let mut mine = versions(l)?;
        mine.retain(of_task);
        let calls = calls(l)?;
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
            let its = |s: &Session| s.task.as_deref() == Some(id);
            for session in sessions(l)?.into_iter().filter(its) {
                let live = self.live.get(&session.id);
                let as_it_is = live.map(|live| live.as_it_is());
                out += &session_line(&as_it_is.unwrap_or(session.clone()));
                if let Some(retry) = live.and_then(|live| live.retry) {
                    out += &format!("  {retry}: its tool gets no answer\n");
                }
                if let Some(record) = self.record_of(records, &session.id) {
                    out += &format!("  its record: {}\n", record.display());
                }
            }
        } else if mine.is_empty() {
            return Err(refused(&format!("there is no {id}")));
        }
        // The end of the task is no news after this, and what its worker changed for all is part of it.
        for set in instruments(l)?
            .iter()
            .filter(|o| has_all && o.task.as_deref() == Some(id))
        {
            out += &format!(
                "put {} in use as {}: {}\n",
                set.name,
                set.id,
                line(&set.text)
            );
        }
        // Those that worked on a version stand with it.
        let is_alone = |c: &Call| !mine.iter().any(|v| c.version.as_ref() == Some(&v.id));
        let its = calls
            .iter()
            .filter(|c| has_all && c.task.as_deref() == Some(id));
        let its: Vec<Call> = its.filter(|c| is_alone(c)).cloned().collect();
        if !its.is_empty() {
            // All of them: none is news after this.
            out += &format!("calls\n{}", call_lines(&its, its.len()));
        }
        for version in &mine {
            let from = version.from.as_deref().unwrap_or("the project");
            out += &format!("version {}, from {from}\n", version.id);
            if !version.left_out.is_empty() {
                out += &format!("  left out: {}\n", version.left_out.join(", "));
            }
            let had_it = |c: &&Call| has_all && c.version.as_ref() == Some(&version.id);
            for c in calls.iter().filter(had_it) {
                out += &format!("  {}  {}: {}\n", c.id, c.instrument, c.result());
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

/// The words of the owner as an answer brings them.
fn new_words(home: &Path, new: &[&Message], is_draft: bool) -> String {
    let new = new.iter().map(|m| m.text.as_str());
    let said = |text| format!("\nThe owner wrote: \"{text}\"");
    let mut words: String = new.clone().map(said).collect();
    let images = about_images(home, new, is_draft);
    if !images.is_empty() {
        words += &format!("\n{images}");
    }
    words
}

fn tell_owner(records: &mut Records, text: String) -> Result<String> {
    let message = Message {
        id: next_id(records.ledger(), "n")?,
        who: Who::Keeper,
        text,
        result: None,
        branch: None,
        folder: None,
        instead_of: None,
        at: DateTime::UNIX_EPOCH,
    };
    record(records, "message.said", &message)?;
    Ok("said".to_string())
}

/// Keeps the keeper's line on where the goal stands, in place of the one before.
fn say_status(records: &mut Records, text: &str) -> Result<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let long = text.chars().count();
    if long > LINE_MAX_CHARS {
        return Err(refused(&format!(
            "that is too long: a status has at most {LINE_MAX_CHARS} characters, and this has {long}"
        )));
    }
    let done = if text.is_empty() {
        "taken away"
    } else {
        "said"
    };
    let at = DateTime::UNIX_EPOCH;
    record(records, "status.said", &Status { text, at })?;
    Ok(done.to_string())
}

/// `t5.1`, or `t5` for the last version of that task.
pub(crate) fn named_version(l: &Ledger, id: &str) -> Result<Version> {
    match last_version(l, id)? {
        Some(last) => Ok(last),
        None => find_version(l, id),
    }
}

fn last_version(l: &Ledger, task: &str) -> Result<Option<Version>> {
    let all = versions(l)?.into_iter().rev();
    Ok(all.into_iter().find(|v| v.task == task))
}

fn state_of(set: &Instrument) -> &'static str {
    match set.state {
        InstrumentState::InUse => "put in use",
        InstrumentState::Dropped => "taken out of use",
    }
}

fn by_whom(set: &Instrument) -> String {
    let task = set.task.as_ref();
    task.map(|task| format!(" by {task}")).unwrap_or_default()
}

fn look_at_set(records: &Records, set: &Instrument, now: DateTime<Utc>) -> String {
    let (id, name) = (&set.id, &set.name);
    let (state, since, by) = (state_of(set), clock(set.at, now), by_whom(set));
    let mut out = format!("{name}, {id}, {state} {since}{by}");
    out += &format!("\n{}", set.text);
    if set.state == InstrumentState::InUse {
        out += &format!("\nits files: {}", instrument_dir(records, id).display());
    }
    out
}

fn look_at_call(records: &Records, c: &Call, now: DateTime<Utc>) -> Result<String> {
    let mut out = format!("{}, {}, {}, by {}\n", c.id, c.what(), c.set, whose(c));
    if !c.args.is_empty() {
        out += &format!("given: {}\n", c.args);
    }
    let started = clock(c.started_at, now);
    out += &match (&c.end, c.ended_at) {
        (Some(end), Some(at)) => format!("started {started}, until {}: {end}\n", clock(at, now)),
        _ => format!("started {started}, is running\n"),
    };
    out += &format!("its folder: {}\n", call_dir(records, &c.id).display());
    let mut spoke = wakes(records.ledger())?;
    spoke.retain(|k| k.call.as_ref() == Some(&c.id));
    for line in what_they_said(&spoke) {
        out += &format!("{line}\n");
    }
    let desk = call_desk(records, &c.id);
    let has_failed = c.end.as_ref().is_some_and(|end| end.starts_with(FAILED));
    for (file, title) in [("out", "it printed:"), ("err", "its errors:")] {
        let printed = last_bytes(&desk.join(file));
        if !printed.is_empty() && (file == "out" || has_failed) {
            out += &format!("{title}\n{printed}\n");
        }
    }
    Ok(out.trim_end().to_string())
}

fn call_lines(calls: &[Call], most: usize) -> String {
    let lines = calls.iter();
    let lines = lines.map(|c| format!("  {}  {}: {}\n", c.id, c.what(), line(&c.result())));
    newest(&lines.collect::<Vec<_>>(), most)
}

/// The last ones, the newest first, and how many there were before.
fn newest(lines: &[String], most: usize) -> String {
    let mut last: String = lines.iter().rev().take(most).cloned().collect();
    if lines.len() > most {
        last += &format!("  and {} before\n", lines.len() - most);
    }
    last
}

pub(crate) fn whose(call: &Call) -> &str {
    call.task.as_deref().unwrap_or("the keeper")
}

fn minutes_since(then: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    (now - then).num_minutes().max(0)
}

/// One line for the account, one for each model that is closed on it, and one for the models of other
/// vendors in it when they have limits of their own: they can be open when the account is closed.
fn account_lines(account: &Account, at_work: usize, now: DateTime<Utc>) -> String {
    let (id, limits) = (&account.id, &account.limits);
    // The owner may speak of it by the name that they gave it.
    let who = match account.full_name() {
        Some(name) => format!("{id} \"{name}\""),
        None => id.clone(),
    };
    if !account.signed_in {
        return format!("  {who}  signed out\n");
    }
    let outside = account.outside_plan(now).map(|c| (String::new(), c));
    let closed = limits
        .closed
        .iter()
        .chain(outside.iter().map(|(m, c)| (m, c)));
    let closed = closed.filter(|(_, c)| c.until > now);
    let mut lines = String::new();
    let mut is_closed = false;
    for (model, c) in closed {
        is_closed |= model.is_empty();
        let name = match model.as_str() {
            "" => who.clone(),
            model => format!("{id} for {}", model.trim_start_matches(OF_MODEL)),
        };
        lines += &format!(
            "  {name}  closed until {}: {}\n",
            clock(c.until, now),
            c.why
        );
    }
    let others = limits.of_others(now);
    if !others.is_empty() {
        let left = left_of(others, 1.0, now);
        lines += &format!("  {id} for models of other vendors  {left}\n");
    }
    if is_closed {
        return lines;
    }
    let most = if limits.is_paid { PLAN_ENDS } else { 1.0 };
    let left = match left_of(limits.known(now), most, now) {
        nothing if nothing.is_empty() => "not known how much is left".to_string(),
        left => left,
    };
    let none = match limits.no_five_hours {
        true => "; no 5-hour limit",
        false => "",
    };
    let paid = match limits.is_paid {
        true => format!(
            "; paid usage is on: hx stops at {} % left",
            percent_left(PLAN_ENDS)
        ),
        false => String::new(),
    };
    let at_work = match at_work {
        0 => String::new(),
        n => format!("; {n} at work"),
    };
    format!("  {who}  {left}{none}{paid}{at_work}\n{lines}")
}

/// `60 % left of 5 hours, resets 14:00; 80 % left of the week, resets 2 Jan 14:00: 0.55 % an hour`. The
/// last is what can be used in each hour so that nothing is left at the reset, and nothing is missing
/// before it, if hx uses so much of it at most. The 5 hours have none: they only bound what is used at once.
fn left_of(limits: Vec<(&str, Window)>, most: f64, now: DateTime<Utc>) -> String {
    let each = limits.into_iter().map(|(name, w)| {
        let of = match name {
            "" => String::new(),
            FIVE_HOURS => " of 5 hours".to_string(),
            name => format!(" of the {}", name.replace('_', " ")),
        };
        let resets = w.resets_at.map(|t| format!(", resets {}", clock(t, now)));
        let resets = resets.unwrap_or_default();
        let until = w.resets_at.filter(|_| !["", FIVE_HOURS].contains(&name));
        let hourly = until.map(|t| {
            let hours = ((t - now).num_minutes() as f64 / 60.0).max(1.0);
            let left = (most - w.used).clamp(0.0, 1.0) * 100.0;
            format!(": {:.2} % an hour", left / hours)
        });
        let hourly = hourly.unwrap_or_default();
        format!("{} % left{of}{resets}{hourly}", percent_left(w.used))
    });
    each.collect::<Vec<_>>().join("; ")
}

/// Each model by the name that a task takes, with its efforts.
fn model_lines(models: std::result::Result<Vec<Model>, AdapterError>) -> String {
    let models = match models {
        Ok(models) => models,
        Err(e) => {
            let why = match e {
                AdapterError::Plain(why)
                | AdapterError::ProbeFailed(why)
                | AdapterError::SpawnFailed(why) => why,
                e => e.to_string(),
            };
            let why = line(&why);
            return format!("its tool did not say which models it has: {why}");
        }
    };
    let lines = models.into_iter().map(|m| {
        let shown = Some(m.shown).filter(|shown| *shown != m.name);
        let shown = shown.map(|s| format!(" ({s})")).unwrap_or_default();
        let efforts = match m.efforts.join(", ") {
            none if none.is_empty() => none,
            efforts => format!(": {efforts}"),
        };
        format!("\n  {}{shown}{efforts}", m.name)
    });
    format!("models, and their efforts{}", lines.collect::<String>())
}

/// `session w2 on claude-1, started with model big, effort high; big-5 answered in place of big-6`
fn session_line(s: &Session) -> String {
    let model = s.model.as_ref().map(|m| format!("model {m}"));
    let model = model.unwrap_or("no model named".to_string());
    let effort = s.effort.as_ref().map(|e| format!(", effort {e}"));
    let answered = s.answered.as_ref().map(|m| format!("; {m} answered"));
    let of = s.in_place_of.as_ref().map(|m| format!(" in place of {m}"));
    let more = [effort, answered, of].into_iter().flatten();
    format!(
        "session {} on {}, started with {model}{}\n",
        s.id,
        s.account,
        more.collect::<String>()
    )
}

/// The time of day, with the day when it is not today.
pub fn clock(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let (at, now) = (at.with_timezone(&Local), now.with_timezone(&Local));
    let is_today = at.date_naive() == now.date_naive();
    at.format(if is_today { "%H:%M" } else { "%-d %b %H:%M" })
        .to_string()
}

/// How long ago that was, in one unit: `12 min ago`.
pub fn ago(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    match minutes_since(at, now) {
        0 => "just now".to_string(),
        m @ 1..=59 => format!("{m} min ago"),
        m if m < 48 * 60 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / (24 * 60)),
    }
}

/// The start of a text in one line, not too long.
fn start_of(text: &str) -> String {
    let all = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match truncate_str_chars(&all, SAID_BYTES) {
        start if start.len() < all.len() => format!("{start} ..."),
        _ => all,
    }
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

    #[test]
    fn an_age_has_one_unit() {
        let now = Utc::now();
        for (minutes, age) in [
            (-1, "just now"),
            (0, "just now"),
            (1, "1 min ago"),
            (59, "59 min ago"),
            (60, "1 h ago"),
            (47 * 60 + 59, "47 h ago"),
            (48 * 60, "2 days ago"),
        ] {
            assert_eq!(ago(now - Duration::minutes(minutes), now), age);
        }
    }

    /// Without an answer the request is taken back.
    #[test]
    fn without_an_answer_the_request_is_taken_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let line = ["look".to_string()];
        assert_eq!(client_within(tmp.path(), &line, SHORT), 3);
        assert_eq!(take_requests(tmp.path()), []);
    }

    /// Whatever hx has taken is waited for, or it would be asked for twice. When hx has lost it the
    /// wait ends.
    #[test]
    fn a_client_waits_for_as_long_as_hx_holds_its_request() {
        for (line, is_answered) in [("run bench", true), ("wait c7", true), ("wait c7", false)] {
            let tmp = tempfile::TempDir::new().unwrap();
            let folder = tmp.path().to_path_buf();
            let hx = std::thread::spawn(move || loop {
                if let [request] = &take_requests(&folder)[..] {
                    std::thread::sleep(SHORT * 10);
                    if !is_answered {
                        return fresh_box(&folder).unwrap();
                    }
                    let reply = Reply::new(request.id.clone(), Ok("late".to_string()));
                    return send_reply(&folder, &reply).unwrap();
                }
            });
            let line: Vec<String> = line.split(' ').map(String::from).collect();
            let code = if is_answered { 0 } else { 3 };
            assert_eq!(client_within(tmp.path(), &line, SHORT), code);
            hx.join().unwrap();
            assert_eq!(fs::read_dir(tmp.path().join("outbox")).unwrap().count(), 0);
        }
    }
}
