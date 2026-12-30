//! Programs that a session has left running in its folder. Most of them are in its process group and
//! end with it; one that made a group of its own is found by its working folder.

use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "linux"))]
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "linux"))]
use hx_adapters::adapter::run_command_with_timeout;
#[cfg(target_os = "linux")]
use hx_adapters::proc;

use crate::keeper_loop::STOP_GRACE;

/// Ends each program of this user that works inside `folder` and has no terminal: one with a
/// terminal is the owner's, who looks around there. `is_spared` takes a process group and its folder.
pub(crate) fn end_leftovers(folder: &Path, is_spared: impl Fn(u32, &Path) -> bool) {
    let Ok(folder) = fs::canonicalize(folder) else {
        return;
    };
    let mut inside = working_folders();
    // Linux writes " (deleted)" behind a folder that is gone: what was inside still is.
    inside.retain(|p| p.folder.starts_with(&folder) && !is_spared(p.group, &p.folder));
    let ids: Vec<i32> = inside.iter().map(|p| p.id).collect();
    let left = without_terminal(&ids);
    left.iter().for_each(|id| signal(*id, libc::SIGTERM));
    let start = Instant::now();
    while left.iter().any(|id| is_alive(*id)) && start.elapsed() < STOP_GRACE {
        sleep(Duration::from_millis(20));
    }
    left.iter().for_each(|id| signal(*id, libc::SIGKILL));
}

struct Program {
    id: i32,
    group: u32,
    folder: PathBuf,
}

/// The programs of this user, each with its working folder.
#[cfg(target_os = "linux")]
fn working_folders() -> Vec<Program> {
    // SAFETY: it takes nothing and cannot fail.
    let user = unsafe { libc::getuid() };
    let program = |id: u32| {
        let about = proc::folder(id);
        let is_ours = fs::metadata(&about).ok()?.uid() == user;
        Some(Program {
            id: i32::try_from(id).ok().filter(|id| is_ours && *id > 1)?,
            group: proc::stat(id)?.group,
            folder: fs::read_link(about.join("cwd")).ok()?,
        })
    };
    proc::all().into_iter().filter_map(program).collect()
}

#[cfg(target_os = "linux")]
fn without_terminal(ids: &[i32]) -> Vec<i32> {
    let has_none = |id: &i32| proc::stat(*id as u32).is_some_and(|s| !s.has_terminal);
    ids.iter().copied().filter(has_none).collect()
}

/// The programs of this user, each with its working folder.
#[cfg(not(target_os = "linux"))]
fn working_folders() -> Vec<Program> {
    // SAFETY: it takes nothing and cannot fail.
    let user = unsafe { libc::getuid() }.to_string();
    let mut lsof = Command::new("/usr/sbin/lsof");
    // One letter begins each line: `p` the number, `g` the group, `n` the folder. In another
    // language than this one it would write a name with an accent in signs of its own.
    lsof.env("LC_ALL", "en_US.UTF-8")
        .args(["-a", "-u", &user, "-d", "cwd", "-F", "pgn"]);
    let mut found = Vec::new();
    let (mut id, mut group) = (0, 0);
    for line in said(&mut lsof).lines() {
        let Some((kind, rest)) = line.split_at_checked(1) else {
            continue;
        };
        match kind {
            "p" => id = rest.parse().unwrap_or_default(),
            "g" => group = rest.parse().unwrap_or_default(),
            "n" if id > 1 => found.push(Program {
                id,
                group,
                folder: rest.into(),
            }),
            _ => {}
        }
    }
    found
}

#[cfg(not(target_os = "linux"))]
fn without_terminal(ids: &[i32]) -> Vec<i32> {
    if ids.is_empty() {
        return Vec::new();
    }
    let ids: Vec<String> = ids.iter().map(i32::to_string).collect();
    let mut ps = Command::new("/bin/ps");
    ps.args(["-o", "pid=,tty=", "-p", &ids.join(",")]);
    let said = said(&mut ps);
    let lines = said.lines().filter_map(|l| l.trim().split_once(' '));
    let without = lines.filter(|(_, terminal)| terminal.trim() == "??");
    without.filter_map(|(id, _)| id.parse().ok()).collect()
}

#[cfg(not(target_os = "linux"))]
fn said(command: &mut Command) -> String {
    let answer = run_command_with_timeout(command, Duration::from_secs(10), STOP_GRACE);
    let printed = answer.map(|a| a.stdout).unwrap_or_default();
    String::from_utf8_lossy(&printed).into_owned()
}

#[cfg(target_os = "linux")]
pub(crate) fn is_alive(id: i32) -> bool {
    proc::stat(id as u32).is_some_and(|s| !s.has_ended)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn is_alive(id: i32) -> bool {
    // SAFETY: signal 0 only asks.
    unsafe { libc::kill(id, 0) == 0 }
}

fn signal(id: i32, signal: i32) {
    // SAFETY: a number above 1 names one program, and never a group.
    unsafe {
        libc::kill(id, signal);
    }
}
