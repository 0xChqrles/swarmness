//! The home of a goal: found by its project, and made when the owner has typed what they want.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use hx_adapters::AdapterError;
use hx_core::keeper::{GoalFile, GOAL, START};
use hx_core::{load_charter, record_charter, sha256_hex, CharterState, Ledger};
use serde_json::json;

use crate::common::{atomic_write_json, Result};
use crate::keeper_loop::write_program;
use crate::morning::open_verified_ledger;
use crate::versions::{make_whole, project_of, short_name, Versions};

/// The home of the newest goal of `project` that is open, a folder as [`project_of`] gives it. A
/// project has one open goal at most, so only the newest is asked.
pub fn find_goal(root: &Path, project: &Path) -> Result<Option<PathBuf>> {
    let goals = goals_of(root, project);
    let Some(home) = newest(&goals)?.map(|n| goals.join(n.to_string())) else {
        return Ok(None);
    };
    let ledger = open_verified_ledger(&home)?;
    let state = load_charter(&ledger.ledger, GOAL)?.0;
    let is_open = matches!(state, CharterState::Draft | CharterState::Active);
    Ok(is_open.then_some(home))
}

/// Makes the home of a new goal, or returns the one that somebody else made first.
pub fn start_goal(root: &Path, project: &Path, words: &str) -> Result<PathBuf> {
    let project = project_of(project)?;
    check_place(root, &project)?;
    let goals = goals_of(root, &project);
    // The number first: a goal made after this line has the same one, and one of the two loses.
    let home = goals.join((newest(&goals)?.unwrap_or(0) + 1).to_string());
    if let Some(open) = find_goal(root, &project)? {
        return Ok(open);
    }
    let made = make_whole(&home, |new| fill(new, &project, words));
    match made {
        Err(_) if home.exists() => {}
        made => made?,
    }
    Ok(home)
}

/// Writes a home. It is renamed afterwards, so no file in it may hold its path.
fn fill(home: &Path, project: &Path, words: &str) -> Result<()> {
    let kept = Versions::open(home).start(project)?;
    let goal = GoalFile {
        project: project.to_path_buf(),
        port: None,
    };
    atomic_write_json(&home.join("goal.json"), &goal)?;

    let mut ledger = Ledger::open(home)?;
    let words = toml_text(words)?;
    let charter = format!("[goal]\nstatement = {words}\n[done]\ntext = {words}\n");
    record_charter(&mut ledger, GOAL, &charter, "owner")?;
    let active = json!({"id": GOAL, "state": CharterState::Active.as_str()});
    ledger.append("charter.changed", "owner", active)?;

    let version = json!({"id": START, "task": START, "commit": kept.commit,
        "left_out": kept.left_out, "measures": []});
    ledger.append("version.kept", "runner", version)?;
    write_empty_pack(&home.join("pack"))
}

/// The supervisor needs a pack to start. This one measures nothing, and no goal of `hx` asks it to.
fn write_empty_pack(pack: &Path) -> Result<()> {
    fs::create_dir_all(pack.join("start"))?;
    for name in ["CONTRACT.md", "RULES.md"] {
        fs::write(pack.join(name), "Not used.\n")?;
    }
    write_program(&pack.join("nothing"), "#!/bin/sh\nexit 1\n")?;
    let nothing = "cmd = \"./nothing\"\nneeds = \"none\"\ntimeout_s = 60\n";
    let manifest = format!(
        "editable = [\"none\"]\n\n[pack]\nname = \"goal\"\nunit = \"none\"\nsource = \"start\"\n\
         contract = \"CONTRACT.md\"\nrules = \"RULES.md\"\n\n\
         [build]\n{nothing}\n[check]\n{nothing}\n[run]\n{nothing}\n\
         [official]\ncmd = \"./nothing\"\nmax_in_flight = 1\n\n\
         [protocol]\nversion = 1\nrounds = 2\nlead_in = 0\nstart_age_s = 0\nage_tolerance_s = 1\n\n\
         [verdict]\nsmallest_gain = 1\nplanned_job_error = 0\n\n[export]\nallow = [\"none\"]\n"
    );
    Ok(fs::write(pack.join("pack.toml"), manifest)?)
}

/// A text as TOML takes it. TOML allows no control characters but these two.
fn toml_text(text: &str) -> Result<String> {
    let is_kept = |c: &char| matches!(c, '\n' | '\t') || !c.is_control();
    let text: String = text.chars().filter(is_kept).collect();
    Ok(serde_json::to_string(&text)?)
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
