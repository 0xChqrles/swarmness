//! Tells the owner that they are needed, with a notification of the system
//! (`docs/spec/processes.md`).

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use hx_adapters::accounts::find_program;
use serde::{Deserialize, Serialize};

use crate::common::{atomic_write_json, Result};
use crate::keeper_loop::{KeeperConfig, SLEPT};

/// Nobody can be the keeper for this long: then it is no short failure any more. PROPOSED.
const LACKING: Duration = Duration::from_secs(15 * 60);
/// A goal says one thing in this time, and the most important one.
const AT_MOST: Duration = Duration::from_secs(60);
/// How long the sign of a window that the owner looks at counts. The window renews it sooner.
const LOOKS: Duration = Duration::from_secs(5);
pub const RENEWED: Duration = Duration::from_secs(2);

/// What the owner is needed for, the most important last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Need {
    Result,
    Answer,
    Keeper,
}

impl Need {
    /// It can show on a locked screen, so nobody's words are in it.
    fn words(self) -> &'static str {
        match self {
            Self::Result => "There is a result.",
            Self::Answer => "The keeper needs an answer.",
            Self::Keeper => "The keeper cannot go on. Open hx to see why.",
        }
    }
}

/// Where a notification shows. No test may use the real one.
pub trait Notify: Send + Sync {
    fn show(&self, title: &str, text: &str);
}

pub struct RealNotify;

impl Notify for RealNotify {
    /// Nobody waits for it, and one that is missing or fails says nothing.
    fn show(&self, title: &str, text: &str) {
        let (name, args) = program();
        // Found like the tools of the vendors: whoever has stand-ins for those has one for this too.
        let Some(program) = find_program(name) else {
            return;
        };
        let mut command = Command::new(program);
        command.args(args).args([title, text]);
        command.stdin(Stdio::null()).stdout(Stdio::null());
        if let Ok(mut child) = command.stderr(Stdio::null()).spawn() {
            // Else it would stay as a zombie for as long as the engine runs.
            std::thread::spawn(move || child.wait());
        }
    }
}

/// The title and the text come after these. They are never a part of the script.
fn program() -> (&'static str, &'static [&'static str]) {
    match cfg!(target_os = "macos") {
        true => (
            "osascript",
            &[
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
            ],
        ),
        false => ("notify-send", &["--app-name=hx", "--"]),
    }
}

/// What the owner still has to hear of one goal.
#[derive(Default)]
pub(crate) struct Notices {
    waits: Option<Need>,
    said_at: Option<Duration>,
    last_pass: Option<Duration>,
    /// Nobody could be the keeper in this pass.
    lacks: bool,
    /// For how long that has been so while the computer was awake.
    lacked: Duration,
    /// The owner has heard of it.
    pub(crate) is_told: bool,
}

impl Notices {
    pub(crate) fn needs(&mut self, need: Need) {
        self.waits = self.waits.max(Some(need));
    }

    /// There is a reason for a keeper, and nobody can be it now.
    pub(crate) fn lacks_keeper(&mut self) {
        self.lacks = true;
    }

    /// There is one, and it has got no answer for this long.
    pub(crate) fn has_lacked(&mut self, time: Duration) {
        self.lacked = self.lacked.max(time);
    }

    /// There is one, or no reason for one: the next time that nobody can be it is another one.
    pub(crate) fn lacks_nobody(&mut self) {
        (self.lacks, self.lacked, self.is_told) = (false, Duration::ZERO, false);
    }

    /// The end of a pass: says what is due.
    pub(crate) fn pass(&mut self, config: &KeeperConfig, home: &Path, mono: Duration) {
        let last = self.last_pass.replace(mono).unwrap_or(mono);
        let since = mono.saturating_sub(last);
        if std::mem::take(&mut self.lacks) && since <= SLEPT {
            self.lacked += since;
        }
        if self.lacked >= LACKING && !self.is_told {
            self.is_told = true;
            self.needs(Need::Keeper);
        }
        let Some(need) = self.waits else { return };
        // What the owner has seen, or does not want to hear, is not said later either.
        if is_looked_at(home) || !are_on(&config.root) {
            self.waits = None;
            return;
        }
        if self.said_at.is_some_and(|at| mono < at + AT_MOST) {
            return;
        }
        (self.waits, self.said_at) = (None, Some(mono));
        let name = config.project.file_name().unwrap_or_default();
        let title = format!("hx: {}", name.to_string_lossy());
        config.notify.show(&title, need.words());
    }
}

// --- the switch ----------------------------------------------------------------------------------

/// `notifications.json`, for every project.
#[derive(Serialize, Deserialize)]
struct Switch {
    on: bool,
}

const SWITCH: &str = "notifications.json";

/// Without the file, or when nobody can read it, they are on.
pub fn are_on(root: &Path) -> bool {
    let raw = fs::read(root.join(SWITCH)).unwrap_or_default();
    serde_json::from_slice(&raw).map_or(true, |switch: Switch| switch.on)
}

pub fn turn(root: &Path, on: bool) -> Result<()> {
    atomic_write_json(&root.join(SWITCH), &Switch { on })
}

// --- the window that the owner looks at ----------------------------------------------------------

/// In the home of the goal. Its time says when the window last had the focus.
const LOOKED_AT: &str = "looked-at";

/// The owner looks at a window of this goal. What cannot be written costs a notification too many.
pub fn note_look(home: &Path) {
    let _ = fs::write(home.join(LOOKED_AT), std::process::id().to_string());
}

pub fn end_look(home: &Path) {
    let _ = fs::remove_file(home.join(LOOKED_AT));
}

fn is_looked_at(home: &Path) -> bool {
    let sign = fs::metadata(home.join(LOOKED_AT)).and_then(|sign| sign.modified());
    // A window that broke leaves its sign.
    sign.is_ok_and(|at| at.elapsed().is_ok_and(|ago| ago < LOOKS))
}
