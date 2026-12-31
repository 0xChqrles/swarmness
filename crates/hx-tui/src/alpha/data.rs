//! What the window shows, read from the records of a goal. Nothing here writes.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{self, can_start, Account};
use hx_bench::ask::clock;
use hx_bench::common::{read_start, usual};
use hx_bench::control::FINISH;
use hx_bench::engine::{Disk, RealDisk};
use hx_bench::goal::{find_goal, keeper_folder};
use hx_bench::images;
use hx_bench::keeper_loop::{who_is_next, DISK_LEFT, GOAL_FILE, OWNERS_TURN};
use hx_bench::notices::are_on;
use hx_bench::records::{is_engine_running, open_verified_ledger};
use hx_bench::versions::{git_here, what_it_starts_from};
use hx_core::keeper::{
    self, Call, GoalFile, Instrument, InstrumentState, Message, Role, Session, Status, Task, Turn,
    TurnTo, Version, Who, PAGE,
};
use hx_core::Ledger;

use super::screens::is_live;
use crate::text::is_clean;

/// The most that is shown of the files of an instrument, and of what changed in them.
const PAPERS_MAX_BYTES: u64 = 256 * 1024;
/// The most that is read of the goal while it is a draft, beside one that was in force before: those are
/// the owner's own words. PROPOSED.
const DRAFT_MAX_BYTES: u64 = 64 * 1024;

/// What hx keeps running for an instrument in use.
#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub name: String,
    /// Why it is down.
    pub trouble: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// Those that hx may use.
    pub accounts: Vec<Account>,
    /// Those that the owner has turned off, and those that are on their way out.
    pub others: Vec<Account>,
    /// Who the next keeper is asked to be, as [`accounts::Want::read`] reads it.
    pub keeper: Option<String>,
    /// The owner has turned the notifications off.
    pub is_quiet: bool,
    pub home: Option<PathBuf>,
    /// While it is a draft, the words with which the talk began.
    pub goal: Option<String>,
    /// The owner and the keeper still work the goal out.
    pub is_draft: bool,
    /// The goal of a draft as the keeper has it written down by now.
    pub draft: Option<String>,
    /// It is longer than what hx reads of it.
    pub is_draft_cut: bool,
    /// The keeper waits for the owner to write.
    pub is_owners_turn: bool,
    /// Each `/start` and `/goal` of the owner, in order. A start without a talk before it is none.
    pub turns: Vec<Turn>,
    /// Nobody goes back to before this: the last of them, or the start.
    pub since: DateTime<Utc>,
    /// When the owner put the goal in other words.
    pub goal_at: Option<DateTime<Utc>>,
    /// The same for the work before a `/goal`: when they said it, and the words.
    pub earlier_goals: Vec<(DateTime<Utc>, String)>,
    pub messages: Vec<Message>,
    /// The highest number that an image of the goal has, 0 without any.
    pub last_image: u32,
    /// From when to when the talk went a way that the owner has taken back.
    pub forgotten: Vec<(DateTime<Utc>, DateTime<Utc>)>,
    /// Where the goal stands, as the keeper said it last.
    pub status: Option<Status>,
    pub tasks: Vec<Task>,
    pub versions: Vec<Version>,
    pub sessions: Vec<Session>,
    /// The history of all of them, the newest last.
    pub instruments: Vec<Instrument>,
    pub calls: Vec<Call>,
    /// Whether a page is in use, also one that is not online.
    pub has_page: bool,
    /// Where the page is, while one is online.
    pub port: Option<u16>,
    /// Why it does not answer there.
    pub page_trouble: Option<String>,
    /// The services beside the page, also while the goal is stopped.
    pub services: Vec<Service>,
    pub stopped: bool,
    /// What is at work ends by itself and nothing new starts. Then the goal stops.
    pub is_finishing: bool,
    pub running: bool,
    pub trouble: Option<String>,
}

impl View {
    /// The work goes on, or it is stopped: there is no draft.
    pub(super) fn has_begun(&self) -> bool {
        self.goal.is_some() && !self.is_draft
    }

    /// The goal was started before, and is worked out once more.
    pub(super) fn is_again(&self) -> bool {
        self.is_draft && !self.turns.is_empty()
    }

    /// The owner typed `/goal` and has said nothing since: no keeper is asked then.
    pub(super) fn is_just_opened(&self) -> bool {
        let is_new = |m: &Message| m.who == Who::Owner && m.at >= self.since;
        self.is_again() && !self.messages.iter().any(is_new)
    }

    /// A session or a call runs.
    pub(super) fn is_at_work(&self) -> bool {
        self.running && (self.has_call() || self.sessions.iter().any(is_live))
    }

    /// A call runs. In a talk it is one from the work before.
    pub(super) fn has_call(&self) -> bool {
        self.calls.iter().any(|c| c.end.is_none())
    }

    /// Whether the goal was worked out at that time, and not worked on.
    pub(super) fn is_talk_at(&self, at: DateTime<Utc>) -> bool {
        let begins_work = |turn: &Turn| turn.to == TurnTo::Work;
        match self.turns.iter().rfind(|turn| turn.at <= at) {
            Some(turn) => !begins_work(turn),
            None => self.turns.first().map_or(self.is_draft, begins_work),
        }
    }
}

/// The accounts, and the open goal of `project` if there is one.
pub fn read(root: &Path, project: &Path) -> io::Result<View> {
    let mut view = match find_goal(root, project).map_err(io::Error::other)? {
        Some(home) => read_goal(&home)?,
        None => View::default(),
    };
    let all = accounts::load(root).map_err(io::Error::other)?;
    let choice = accounts::keeper_choice(root).map_err(io::Error::other)?;
    let last = view.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    view.keeper = who_is_next(last, choice.as_ref());
    view.is_quiet = !are_on(root);
    (view.accounts, view.others) = all.into_iter().partition(|a| a.selected);
    Ok(view)
}

/// One goal, without the accounts.
pub fn read_goal(home: &Path) -> io::Result<View> {
    let opened = open_verified_ledger(home).map_err(io::Error::other)?;
    let mut view = records(&opened.ledger).map_err(io::Error::other)?;
    let file: GoalFile = serde_json::from_slice(&fs::read(home.join("goal.json"))?)?;
    view.stopped = home.join("STOP").exists();
    view.is_finishing = view.running && !view.stopped && home.join(FINISH).exists();
    let serves = |o: &&Instrument| can_start(&home.join("instruments").join(&o.id).join("serve"));
    let in_use = keeper::in_use(&view.instruments).into_iter();
    let (page, others): (Vec<_>, Vec<_>) = in_use.filter(serves).partition(|o| o.name == PAGE);
    view.has_page = !page.is_empty();
    let port = file.ports.get(PAGE).copied();
    view.port = port.filter(|_| view.has_page && !view.stopped);
    view.running = is_engine_running(home);
    let trouble = |file: &str| {
        let said = fs::read_to_string(home.join(file)).unwrap_or_default();
        Some(said.trim().to_string()).filter(|t| !t.is_empty())
    };
    let is_full = RealDisk.free(home).is_ok_and(|free| free < DISK_LEFT);
    let full = "Less than 1 GB is free. I go on when there is room.".to_string();
    // What broke is over once an engine runs again.
    view.trouble = trouble("log/trouble")
        .filter(|_| !view.running)
        .or(is_full.then_some(full));
    let of = |name: &str| trouble(&format!("services/{name}/trouble"));
    view.page_trouble = of(PAGE);
    let services = others.into_iter().map(|o| Service {
        name: o.name.clone(),
        trouble: of(&o.name),
    });
    view.services = services.collect();
    view.last_image = images::last(home);
    // After `/start` that file can stay until the keeper of the talk has ended.
    let is_waited_for = view.is_draft && view.running && home.join(OWNERS_TURN).exists();
    view.is_owners_turn = is_waited_for || view.is_just_opened();
    if view.is_draft {
        let own = view.goal.as_ref().filter(|_| view.is_again());
        let most = DRAFT_MAX_BYTES + own.map_or(0, |goal| goal.len() as u64);
        if let Some((text, is_cut)) = draft(home, most) {
            (view.draft, view.is_draft_cut) = (Some(text), is_cut);
        }
    }
    view.home = Some(home.to_path_buf());
    Ok(view)
}

/// It is a file of an agent: no link is followed, and of a long one the start is read.
fn draft(home: &Path, most: u64) -> Option<(String, bool)> {
    let file = keeper_folder(home)?.join(GOAL_FILE);
    let (text, is_cut) = read_start(&file, most).ok()?;
    let text = String::from_utf8_lossy(&text).into_owned();
    Some((text, is_cut)).filter(|(text, _)| !text.trim().is_empty())
}

fn records(l: &Ledger) -> hx_core::Result<View> {
    let talk = keeper::talk(l)?;
    Ok(View {
        goal: Some(talk.goal),
        is_draft: talk.is_draft,
        turns: talk.turns,
        since: talk.since,
        goal_at: talk.goal_at,
        earlier_goals: talk.earlier_goals,
        messages: talk.messages,
        forgotten: talk.forgotten,
        status: keeper::status(l)?,
        tasks: keeper::tasks(l)?,
        versions: keeper::versions(l)?,
        sessions: keeper::sessions(l)?,
        instruments: keeper::instruments(l)?,
        calls: keeper::calls(l)?,
        ..View::default()
    })
}

/// What changed in an instrument since it was put in use before, and its files as text.
pub fn papers(home: &Path, all: &[Instrument], id: &str) -> io::Result<String> {
    let Some(it) = all.iter().find(|o| o.id == id) else {
        return Err(io::Error::other(format!("there is no {id}")));
    };
    let in_use = |o: &&Instrument| o.name == it.name && o.state == InstrumentState::InUse;
    let before = all.iter().take_while(|o| o.id != id).filter(in_use).last();
    let mut text = it.text.trim().to_string();
    if it.state == InstrumentState::Dropped {
        return Ok(text);
    }
    let folder = home.join("instruments");
    if let Some(before) = before {
        let mut diff = Command::new(usual("/usr/bin/diff"));
        // A link may lead anywhere, so it is shown and not followed.
        diff.current_dir(&folder)
            .args(["-ru", "--no-dereference", &before.id, id]);
        let diff = diff.output()?.stdout;
        let diff = &diff[..diff.len().min(PAPERS_MAX_BYTES as usize)];
        let changed = match String::from_utf8_lossy(diff).trim_end() {
            "" => "Nothing.".to_string(),
            changed => changed.to_string(),
        };
        let since = clock(before.at, Utc::now());
        text += &format!("\n\nWhat changed since {since}\n\n{changed}");
    }
    let mut left = PAPERS_MAX_BYTES;
    add_files(&folder.join(id), Path::new(""), &mut left, &mut text)?;
    Ok(text)
}

fn add_files(dir: &Path, below: &Path, left: &mut u64, text: &mut String) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = below.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            add_files(&entry.path(), &name, left, text)?;
            continue;
        }
        let content = if kind.is_symlink() {
            format!("-> {}", fs::read_link(entry.path())?.display())
        } else {
            file_text(&entry.path(), left)
        };
        *text += &format!("\n\n{}\n\n{content}", name.display());
    }
    Ok(())
}

fn file_text(file: &Path, left: &mut u64) -> String {
    let mut bytes = Vec::new();
    let read = fs::File::open(file).and_then(|f| f.take(*left).read_to_end(&mut bytes));
    *left -= bytes.len() as u64;
    match (std::str::from_utf8(&bytes), read) {
        (_, Err(_)) => "It cannot be read.".to_string(),
        (Ok(_), _) if *left == 0 => "It is too long to show.".to_string(),
        (Ok(content), _) => content.trim_end().to_string(),
        (Err(_), _) => "It is not a text.".to_string(),
    }
}

/// The most files of a project that are looked at. PROPOSED.
pub const MOST_FILES: usize = 100_000;

/// The files of a project by their paths in it, to name them: those that git tracks and new ones,
/// without what it ignores for the owner. Without git all of them but the hidden ones.
pub fn files_of(project: &Path, most: usize) -> Vec<String> {
    let mut git = git_here();
    // A question changes nothing in the project, and starts no program that its settings name.
    git.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(project)
        .args(["ls-files", "-z", "-c", "-o", "--exclude-standard"]);
    let named = git.output().map(|out| out.stdout).unwrap_or_default();
    let named = String::from_utf8_lossy(&named);
    let named = named.split('\0').filter(|name| !name.is_empty());
    let mut files: Vec<String> = named.map(String::from).collect();
    if files.is_empty() {
        files = walk(project, most);
    }
    // git names the new ones first, and a folder of them could leave no room for the others.
    files.sort_by_cached_key(|name| name.matches('/').count());
    files.truncate(most);
    // One with such a letter in its name cannot be typed.
    files.retain(|name| is_clean(name));
    files.sort_unstable();
    files.dedup();
    files
}

/// Folder by folder, so that those near the top are there when it is too much.
fn walk(project: &Path, most: usize) -> Vec<String> {
    let (mut files, mut folders) = (Vec::new(), VecDeque::from([PathBuf::new()]));
    let mut seen = 0;
    while let Some(folder) = folders.pop_front() {
        for entry in fs::read_dir(project.join(&folder)).into_iter().flatten() {
            seen += 1;
            if seen > most {
                return files;
            }
            let Ok(entry) = entry else { continue };
            let name = folder.join(entry.file_name());
            let is_hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
            match entry.file_type() {
                _ if is_hidden => {}
                Ok(kind) if kind.is_dir() => folders.push_back(name),
                _ => files.extend(name.to_str().map(String::from)),
            }
        }
    }
    files
}

/// Where the work would start, in words, as `start_goal` would start it.
pub fn start_line(project: &Path) -> String {
    let name = project.file_name().unwrap_or_default().to_string_lossy();
    let Ok(start) = what_it_starts_from(project) else {
        return format!("In {name}.");
    };
    let Some(commit) = start.started_from else {
        return format!("In {name}. No commit here, so I start from the files as they are.");
    };
    let from = format!("In {name}, from the last commit ({commit:.7})");
    let left_out = start.not_in_it;
    if left_out.is_empty() {
        return from + ".";
    }
    let more = if left_out.len() > 3 { ", ..." } else { "." };
    let some = left_out[..left_out.len().min(3)].join(", ");
    format!("{from}, so without {some}{more}")
}
