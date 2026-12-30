//! The home of a goal: found by its project, and made when the owner has typed what they want.

use std::error::Error;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use hx_adapters::AdapterError;
use hx_core::keeper::{
    sessions, talk, tasks, versions, Course, GoalFile, SessionState, TaskState, GOAL, START,
};
use hx_core::{is_open, record_charter, reopen_charter, sha256_hex, start_charter, Ledger};
use serde_json::json;

use crate::common::{atomic_write_bytes, atomic_write_json, plain, Result};
use crate::images::{keep, Images};
use crate::keeper_loop::GOAL_FILE;
use crate::records::{is_engine_running, open_verified_ledger};
use crate::versions::{make_whole, project_of, short_name, Kept, Versions};

/// The home of the newest goal of `project` that is open, a folder as [`project_of`] gives it. A
/// project has one open goal at most, so only the newest is asked.
pub fn find_goal(root: &Path, project: &Path) -> Result<Option<PathBuf>> {
    let goals = goals_of(root, project);
    let Some(home) = newest(&goals)?.map(|n| goals.join(n.to_string())) else {
        return Ok(None);
    };
    let ledger = open_verified_ledger(&home)?;
    Ok(is_open(&ledger.ledger, GOAL)?.then_some(home))
}

/// Makes the home of a new goal on which the work begins at once, or returns the one that somebody
/// else made first.
pub fn start_goal(root: &Path, project: &Path, words: &str) -> Result<PathBuf> {
    open_goal(root, project, words, &Images::new(), Opened::Started)
}

/// How a goal begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// The words begin a talk with the keeper about what the goal is.
    Draft,
    /// The words are the goal.
    Started,
}

/// The same, or a draft, with the images that the words name.
pub fn open_goal(
    root: &Path,
    project: &Path,
    words: &str,
    images: &Images,
    opened: Opened,
) -> Result<PathBuf> {
    let project = project_of(project)?;
    check_place(root, &project)?;
    let goals = goals_of(root, &project);
    // The number first: a goal made after this line has the same one, and one of the two loses.
    let home = goals.join((newest(&goals)?.unwrap_or(0) + 1).to_string());
    if let Some(open) = find_goal(root, &project)? {
        return Ok(open);
    }
    let made = make_whole(&home, |new| fill(new, &project, words, images, opened));
    match made {
        Err(_) if home.exists() => {}
        made => made?,
    }
    Ok(home)
}

/// Whether an agent is at work with this account, in any goal that runs now. Where that cannot be
/// read one may be.
pub fn is_at_work(root: &Path, account: &str) -> bool {
    let inside = |folder: PathBuf| {
        let all = fs::read_dir(folder).into_iter().flatten().flatten();
        all.map(|entry| entry.path())
    };
    let mut homes = inside(root.join("goals")).flat_map(inside);
    homes.any(|home| is_engine_running(&home) && works_with(&home, account).unwrap_or(true))
}

fn works_with(home: &Path, account: &str) -> Result<bool> {
    let all = sessions(&open_verified_ledger(home)?.ledger)?;
    let mut live = all.iter().filter(|s| s.state == SessionState::Started);
    Ok(live.any(|s| s.account == account))
}

/// Writes a home. It is renamed afterwards, so no file in it may hold its path.
fn fill(home: &Path, project: &Path, words: &str, images: &Images, opened: Opened) -> Result<()> {
    let goal = GoalFile {
        project: project.to_path_buf(),
        ports: Default::default(),
    };
    atomic_write_json(&home.join("goal.json"), &goal)?;

    let mut ledger = Ledger::open(home)?;
    let (words, _) = keep(home, words, images)?;
    record_charter(&mut ledger, GOAL, &words)?;
    match opened {
        Opened::Draft => {
            // They can be taken back like all that is said after them.
            let said = json!({"id": "n1", "who": "owner", "text": words});
            ledger.append("message.said", "owner", said)?;
        }
        Opened::Started => {
            let kept = Versions::open(home).start(project)?;
            begin(&mut ledger, None, Some(&kept))?;
        }
    }
    Ok(())
}

/// Where the keeper of the goal in this home works: `work/shop/1/keeper` beside `goals/shop/1`.
pub fn keeper_folder(home: &Path) -> Option<PathBuf> {
    let number = home.file_name()?;
    let goal = home.parent()?;
    let root = goal.parent()?.parent()?;
    let work = root.join("work").join(goal.file_name()?).join(number);
    Some(work.join("keeper"))
}

/// Why a task is over that was not when the owner opened the goal again.
pub(crate) const FOR_THE_GOAL: &str = "the owner stopped the work to change the goal";

/// The owner opens a goal again that was started. It stands in the file of the goal from the first
/// moment, in the words that were in force. The engine then ends what is at work.
pub(crate) fn reopen(ledger: &mut Ledger) -> Result<()> {
    let goal = talk(ledger)?.goal;
    // Before it is on record: until then nobody reads that file.
    if let Some(folder) = keeper_folder(ledger.home_dir()) {
        atomic_write_bytes(&folder.join(GOAL_FILE), goal.as_bytes())?;
    }
    reopen_charter(ledger, GOAL, &goal)?;
    stop_tasks(ledger)
}

/// While a goal is worked out no task is open: none may go on for what was wanted before.
pub(crate) fn stop_tasks(ledger: &mut Ledger) -> Result<()> {
    for mut task in tasks(ledger)? {
        if matches!(task.state, TaskState::Open | TaskState::Running) {
            task.state = TaskState::Stopped;
            task.why = Some(FOR_THE_GOAL.to_string());
            ledger.append("task.changed", "runner", serde_json::to_value(&task)?)?;
        }
    }
    Ok(())
}

/// The owner starts a draft: `goal` is what they saw as the goal, and `more` puts something else on
/// record first. The first time the work begins from the project as it is now. Later it goes on from
/// the versions that are there.
pub(crate) fn start_draft(
    ledger: &mut Ledger,
    goal: &str,
    more: impl FnOnce(&mut Ledger) -> std::result::Result<(), Box<dyn Error>>,
) -> std::result::Result<(), Box<dyn Error>> {
    if goal.trim().is_empty() {
        return Err("a goal needs words".into());
    }
    let home = ledger.home_dir().to_path_buf();
    let copy = || {
        let file: GoalFile = serde_json::from_slice(&fs::read(home.join("goal.json"))?)?;
        Versions::open(&home).start(&file.project)
    };
    // A copy makes the versions anew. A start that broke off before it was on record left the first one.
    let is_first = !Course::of(ledger)?.has_begun() && versions(ledger)?.len() <= 1;
    let kept = is_first.then(copy).transpose().map_err(|e| {
        let why = plain(e).to_string();
        let why = why.trim_end_matches('.');
        format!("I could not copy the project: {why}. The work has not begun.")
    })?;
    // One that broke off when the goal was opened again may have left some.
    stop_tasks(ledger)?;
    more(ledger)?;
    begin(ledger, Some(goal), kept.as_ref())?;
    Ok(())
}

/// The first version stands before the start on record: what has begun has it.
fn begin(ledger: &mut Ledger, goal: Option<&str>, kept: Option<&Kept>) -> Result<()> {
    if let Some(kept) = kept {
        let version = json!({"id": START, "task": START, "commit": kept.commit,
            "left_out": kept.left_out});
        ledger.append("version.kept", "runner", version)?;
    }
    Ok(start_charter(ledger, GOAL, goal)?)
}

/// The home folder and what is above it hold more than one project; hx's own folder holds none.
pub fn check_place(root: &Path, project: &Path) -> Result<()> {
    let root = fs::canonicalize(root)?;
    let owner = std::env::var_os("HOME").and_then(|home| fs::canonicalize(home).ok());
    let holds_too_much =
        root.starts_with(project) || owner.is_some_and(|home| home.starts_with(project));
    if holds_too_much || project.starts_with(&root) {
        let words = "Open a folder with one project in it, then type hx.".to_string();
        return Err(AdapterError::Plain(words).into());
    }
    Ok(())
}

/// `goals/<name>-<8 hex>`: the name is for people, the rest tells two projects of one name apart.
fn goals_of(root: &Path, project: &Path) -> PathBuf {
    let name = project.file_name().unwrap_or_default().to_string_lossy();
    let hash = sha256_hex(project.as_os_str().as_bytes());
    let folder = format!("{}-{}", short_name(&name, "project"), &hash[..8]);
    root.join("goals").join(folder)
}

fn newest(goals: &Path) -> Result<Option<u64>> {
    if !goals.exists() {
        return Ok(None);
    }
    let mut newest = None;
    for entry in fs::read_dir(goals)? {
        let number = entry?.file_name().to_string_lossy().parse().ok();
        newest = newest.max(number);
    }
    Ok(newest)
}
