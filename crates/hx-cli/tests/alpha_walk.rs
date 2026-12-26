//! A goal from the typed word `hx` to the branch in the owner's project, as the owner does it: in
//! a terminal, with the real `hx`, wall, git and instrument. Only the three vendor tools are stubs
//! (`alpha_walks/tool.sh`), so nothing here needs an account, a model or the network.
//!
//! [`Walk`] gets a folder of `alpha_walks/` and nothing else: the goal, the project, and what each
//! agent does. That unlike goals take the same way shows that nothing in hx knows the kind.
//!
//! `HX_WALK_SHOW=1 cargo test -p hx-cli --test alpha_walk -- --nocapture <name>` prints each screen.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::mem::take;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hx_bench::morning::{is_supervisor_running, open_verified_ledger};
use hx_core::keeper::{sessions, versions, SessionEnd, SessionState, Version, GOAL};
use hx_core::Ledger;
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{tcsetwinsize, Winsize};
use tempfile::TempDir;

const LONG: Duration = Duration::from_secs(40);
const SIZE: (usize, usize) = (80, 24);

// --- the terminal --------------------------------------------------------------------------------

/// What a terminal shows: enough of its language for what `hx` prints.
#[derive(Default)]
struct Screen {
    rows: Vec<Vec<char>>,
    at: (usize, usize),
    /// An escape sequence, or a letter of several bytes, that is not whole yet.
    rest: Vec<u8>,
}

impl Screen {
    fn new() -> Self {
        Self {
            rows: vec![vec![' '; SIZE.0]; SIZE.1],
            ..Self::default()
        }
    }

    fn text(&self) -> String {
        let rows = self.rows.iter().map(|r| r.iter().collect::<String>());
        let rows: Vec<String> = rows.map(|r| r.trim_end().to_string()).collect();
        rows.join("\n")
    }

    fn take(&mut self, bytes: &[u8]) {
        self.rest.extend(bytes);
        while let Some(used) = self.step() {
            self.rest.drain(..used);
        }
    }

    /// Carries out what is first in `rest`. `None`: it is not whole.
    fn step(&mut self) -> Option<usize> {
        match *self.rest.first()? {
            0x1b => self.escape(),
            b'\r' => {
                self.at.0 = 0;
                Some(1)
            }
            b'\n' => {
                self.at.1 = (self.at.1 + 1).min(SIZE.1 - 1);
                Some(1)
            }
            byte if byte < 0x20 => Some(1),
            byte => {
                let long = match byte {
                    0xf0.. => 4,
                    0xe0.. => 3,
                    0xc0.. => 2,
                    _ => 1,
                };
                let letter = std::str::from_utf8(self.rest.get(..long)?).unwrap();
                if let Some(cell) = self.rows[self.at.1].get_mut(self.at.0) {
                    *cell = letter.chars().next().unwrap();
                }
                self.at.0 += 1;
                Some(long)
            }
        }
    }

    fn escape(&mut self) -> Option<usize> {
        match *self.rest.get(1)? {
            b'[' => {
                let end = self.rest[2..]
                    .iter()
                    .position(|b| (0x40..0x7f).contains(b))?
                    + 2;
                let inside = String::from_utf8_lossy(&self.rest[2..end]).into_owned();
                let mut numbers = inside.split(';').map(|n| n.parse().unwrap_or(1));
                match self.rest[end] {
                    b'H' => {
                        let (y, x) = (numbers.next().unwrap(), numbers.next().unwrap_or(1));
                        self.at = (x - 1, y - 1);
                    }
                    b'J' => self.rows = Self::new().rows,
                    // Back to the screen of the shell, which the other tools use.
                    b'l' if inside == "?1049" => {
                        *self = Self {
                            rest: take(&mut self.rest),
                            ..Self::new()
                        }
                    }
                    _ => {}
                }
                Some(end + 1)
            }
            // A title or a colour, up to a bell or `ESC \`.
            b']' => {
                let end = self.rest.iter().position(|b| *b == 7);
                let other = self.rest.windows(2).position(|w| w == b"\x1b\\");
                end.map(|e| e + 1).or(other.map(|e| e + 2))
            }
            _ => Some(2),
        }
    }
}

/// `hx` in a terminal of its own.
struct Window {
    keys: File,
    screen: Arc<Mutex<Screen>>,
    hx: Child,
}

impl Window {
    fn open(place: &Place) -> Self {
        let outer = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&outer).unwrap();
        unlockpt(&outer).unwrap();
        let size = Winsize {
            ws_col: SIZE.0 as u16,
            ws_row: SIZE.1 as u16,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let name = ptsname(&outer, Vec::new()).unwrap();
        let mut options = File::options();
        options.read(true).write(true);
        let inner = options.open(name.to_str().unwrap()).unwrap();
        tcsetwinsize(&inner, size).unwrap();
        let hx = place
            .hx()
            .stdin(inner.try_clone().unwrap())
            .stdout(inner.try_clone().unwrap())
            .stderr(inner)
            .spawn()
            .unwrap();
        let mut from: File = outer.into();
        let (keys, screen) = (
            from.try_clone().unwrap(),
            Arc::new(Mutex::new(Screen::new())),
        );
        let to = screen.clone();
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n @ 1..) = from.read(&mut bytes) {
                to.lock().unwrap().take(&bytes[..n]);
            }
        });
        Self { keys, screen, hx }
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().text()
    }

    /// The screen once it shows all of `words`. A sentence may be broken into lines.
    fn sees(&self, words: &[&str]) -> String {
        let start = Instant::now();
        let mut before = String::new();
        loop {
            let text = self.text();
            if text != before && std::env::var_os("HX_WALK_SHOW").is_some() {
                eprintln!("{}\n{text}\n", "=".repeat(SIZE.0));
            }
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if words.iter().all(|w| flat.contains(w)) {
                return text;
            }
            assert!(start.elapsed() < LONG, "no {words:?} on\n{text}");
            before = text;
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn sees_no_more(&self, words: &str) {
        let start = Instant::now();
        while self.text().contains(words) {
            assert!(
                start.elapsed() < LONG,
                "still {words:?} on\n{}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn types(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    /// Opens the panel and takes the entry with this name.
    fn chooses(&mut self, entry: &str) {
        // While it carries something out, the window takes no key and says so in this place.
        self.sees(&["esc menu"]);
        self.types("\x1b");
        let panel = self.sees(&["Go back", entry]);
        // The words of the screen behind it stand beside its rows.
        let place = |l: &str| l.find("Go back").map(|at| l[..at].chars().count());
        let left = panel.lines().find_map(place).unwrap();
        let rows = panel
            .lines()
            .map(|l| l.chars().skip(left).collect::<String>());
        let mut rows = rows.skip_while(|l| !l.starts_with("Go back"));
        let row = rows.position(|l| l.starts_with(entry)).unwrap();
        self.types(&"\x1b[B".repeat(row));
        self.types("\r");
    }

    fn leaves(mut self) {
        self.chooses("Leave, work goes on");
        assert!(self.hx.wait().unwrap().success());
    }
}

impl Drop for Window {
    /// The window of a walk that failed is not in anybody's terminal: nothing else would end it.
    fn drop(&mut self) {
        let _ = self.hx.kill();
        let _ = self.hx.wait();
    }
}

// --- the place -----------------------------------------------------------------------------------

/// A Mac of its own in a temporary folder: a home, the tools, a project and the folder of hx.
struct Place {
    dir: TempDir,
}

fn story(name: &str) -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.join("tests/alpha_walks").join(name)
}

fn copy(from: &Path, to: &Path) {
    let done = Command::new("/bin/cp").arg("-R").args([from, to]).status();
    assert!(done.unwrap().success());
}

impl Place {
    fn new(name: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let place = Self { dir };
        for folder in ["home", "tools"] {
            fs::create_dir(place.top().join(folder)).unwrap();
        }
        // The owner uses Claude on this Mac already.
        fs::create_dir(place.top().join("home/.stub-claude")).unwrap();
        fs::write(place.top().join("home/.stub-claude/signed-in"), "").unwrap();
        for tool in ["claude", "codex", "agy"] {
            copy(&story("tool.sh"), &place.top().join("tools").join(tool));
        }
        copy(&story(name).join("story"), &place.top().join("tools/story"));
        match story(name).join("project") {
            project if project.exists() => copy(&project, &place.project()),
            _ => fs::create_dir(place.project()).unwrap(),
        }
        place
    }

    fn top(&self) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap()
    }

    fn project(&self) -> PathBuf {
        self.top().join("shop")
    }

    fn root(&self) -> PathBuf {
        self.top().join("hx")
    }

    /// `hx` in the project.
    fn hx(&self) -> Command {
        let mut hx = Command::new(env!("CARGO_BIN_EXE_hx"));
        hx.current_dir(self.project())
            .env("HOME", self.top().join("home"))
            .env("HX_ROOT", self.root())
            .env("HX_TOOL_DIR", self.top().join("tools"))
            .env("TERM", "xterm-256color")
            // hx takes it out of the way of the tools.
            .env("ANTHROPIC_API_KEY", "none");
        hx
    }

    fn git(&self, args: &[&str]) -> String {
        let mut git = Command::new("/usr/bin/git");
        git.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=owner", "-c", "user.email=owner@localhost"])
            .arg("-C")
            .arg(self.project());
        let out = git.args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn make_repository(&self) {
        self.git(&["init", "-q", "-b", "main"]);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "The shop"]);
    }

    /// The home of the only goal.
    fn home(&self) -> PathBuf {
        let mut goals = fs::read_dir(self.root().join("goals")).unwrap();
        goals.next().unwrap().unwrap().path().join("1")
    }

    fn with_ledger<T>(&self, ask: impl Fn(&Ledger) -> hx_core::Result<T>) -> T {
        let opened = open_verified_ledger(&self.home()).unwrap();
        ask(&opened.ledger).unwrap()
    }

    fn version(&self, id: &str) -> Version {
        let all = self.with_ledger(versions);
        let ids: Vec<&String> = all.iter().map(|v| &v.id).collect();
        let found = all.iter().find(|v| v.id == id).cloned();
        found.unwrap_or_else(|| panic!("no {id} in {ids:?}"))
    }

    /// The results of a version, each with the instrument that gave it.
    fn results(&self, id: &str) -> Vec<(String, String)> {
        let measures = self.version(id).measures.into_iter();
        let line = |m: hx_core::keeper::Measure| (m.instrument.clone(), m.line());
        measures.map(line).collect()
    }

    /// How the sessions of a task ended, with their accounts.
    fn ends(&self, task: &str) -> Vec<(String, SessionEnd)> {
        let all = self.with_ledger(sessions).into_iter();
        let its = all.filter(|s| s.task.as_deref() == Some(task));
        its.map(|s| (s.account, s.end.unwrap())).collect()
    }

    /// The processes that run something of this place, by a part of their command line.
    fn processes(&self, what: &str) -> Vec<String> {
        let pattern = format!("{what}.*{}", self.top().display());
        let Output { stdout, .. } = Command::new("/usr/bin/pgrep")
            .args(["-f", &pattern])
            .output()
            .unwrap();
        let ids = String::from_utf8(stdout).unwrap();
        ids.lines().map(str::to_string).collect()
    }

    /// Whether the engine keeps the Mac from going to sleep.
    fn is_kept_awake(&self) -> bool {
        let engine = self.processes("_engine").concat();
        let awake = format!("caffeinate -i -w {engine}$");
        let mut pgrep = Command::new("/usr/bin/pgrep");
        let found = pgrep.args(["-f", &awake]).output().unwrap();
        found.status.success()
    }

    fn until(&self, what: &str, is_so: impl Fn() -> bool) {
        let start = Instant::now();
        while !is_so() {
            assert!(start.elapsed() < LONG, "not yet: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Place {
    /// Nothing of a walk that failed goes on.
    fn drop(&mut self) {
        let mut kill = Command::new("/usr/bin/pkill");
        let _ = kill.args(["-9", "-f"]).arg(self.top()).status();
        // The answers to agents are read-only, and would keep the folder from being removed.
        let mut open = Command::new("/bin/chmod");
        let _ = open.args(["-R", "u+w"]).arg(self.top()).output();
    }
}

// --- the walks -----------------------------------------------------------------------------------

/// The first start: connects accounts, says the goal, and stays at the window.
fn walk(place: &Place, name: &str, add: &[&str]) -> Window {
    let mut w = Window::open(place);
    w.sees(&["Which accounts may I use?", "Claude, as you use it now"]);
    w.types("\r");
    w.sees(&["connected"]);
    for account in add {
        let line = format!("Add {account}");
        choose_row(&mut w, &line);
        w.types("\r");
        w.sees(&["hx does not see your password.", "asks you to sign in."]);
        // Its row is there, and not only the news.
        let name = format!("{account} {}", if *account == "Claude" { 2 } else { 1 });
        w.sees(&[
            &format!("{name} is connected."),
            &format!("{name} connected"),
        ]);
    }
    w.types("\x1b");
    w.sees(&["What do you want?"]);
    let goal = fs::read_to_string(story(name).join("goal.txt")).unwrap();
    w.types(goal.trim());
    w.types("\r");
    w
}

/// Goes to this row of the accounts. Which one is chosen is only a colour, so it is counted.
fn choose_row(w: &mut Window, row: &str) {
    let screen = w.sees(&[row]);
    let is_row = |l: &&str| {
        let l = l.trim();
        l.starts_with("Add ") || l.ends_with("as you use it now") || l.contains("  connected")
    };
    let mut rows = screen.lines().filter(is_row);
    let place = rows.position(|l| l.trim() == row).unwrap();
    w.types(&"\x1b[A".repeat(9));
    w.types(&"\x1b[B".repeat(place));
}

fn ends_it(place: &Place, mut w: Window) {
    w.chooses("End this, start something new");
    w.sees(&["What do you want?"]);
    place.until("the engine has ended", || {
        !is_supervisor_running(&place.home())
    });
    let state = place.with_ledger(|l| l.goal_state(GOAL));
    assert_eq!(state.as_deref(), Some("ended"));
    place.until("the parent has ended", || {
        place.processes("_goal").is_empty()
    });
    let live = |s: &hx_core::keeper::Session| s.state == SessionState::Started;
    assert!(!place.with_ledger(sessions).iter().any(live));
    w.chooses("Leave");
    assert!(w.hx.wait().unwrap().success());
}

/// The owner's project after the work: as it was, and with one more branch.
struct Untouched {
    files: String,
    status: String,
}

impl Untouched {
    fn see(place: &Place) -> Self {
        let mut list = Command::new("/bin/sh");
        list.current_dir(place.project());
        list.args([
            "-c",
            "find . -path ./.git -prune -o -type f -print0 | xargs -0 shasum",
        ]);
        Self {
            files: String::from_utf8(list.output().unwrap().stdout).unwrap(),
            status: place.git(&["status", "--porcelain=v2", "--branch"]),
        }
    }

    fn check(&self, place: &Place) {
        let now = Self::see(place);
        assert_eq!(now.files, self.files);
        assert_eq!(now.status, self.status);
    }
}

#[test]
fn a_feature_arrives_as_a_branch() {
    let place = Place::new("feature");
    place.make_repository();
    fs::write(place.project().join("notes.txt"), "not for hx\n").unwrap();
    let before = Untouched::see(&place);

    let mut w = walk(&place, "feature", &["ChatGPT", "Antigravity"]);
    w.sees(&["Do you want a comma between the fields?"]);
    w.types("A comma is fine.\r");
    w.sees(&["Sent."]);
    let done = "It is on branch hx/add-an-export-of-the. Your files are as you left them.";
    let screen = w.sees(&[done, "Both checks pass."]);
    assert!(screen.contains("Instrument 1, since "), "{screen}");

    assert_eq!(
        place.results("t1.1"),
        [("o1".into(), "1 of 2 checks pass.".into())]
    );
    assert_eq!(
        place.results("t3.1"),
        [("o1".into(), "2 of 2 checks pass.".into())]
    );
    let ran = place.git(&["show", "hx/add-an-export-of-the:header.sh"]);
    assert_eq!(ran, "#!/bin/sh\necho name,count");
    // The version was kept for its measure, before the worker had said anything: so it is the task.
    let list = place.git(&["log", "--format=%s", "main..hx/add-an-export-of-the"]);
    let task = "Put the header of hx/t2.1 in front of the export, and measure it.";
    assert!(list.starts_with(task), "{list}");
    before.check(&place);
    ends_it(&place, w);
}

#[test]
fn a_killed_engine_and_a_second_window_change_nothing() {
    let place = Place::new("feature");
    place.make_repository();
    let w = walk(&place, "feature", &["ChatGPT"]);
    w.sees(&["1 worker is on it."]);
    // A second window shows the same goal, and starts nothing.
    let second = Window::open(&place);
    second.sees(&["Write export.sh"]);
    assert_eq!(place.processes("_engine").len(), 1);
    second.leaves();

    let engine = place.processes("_engine");
    let killed = Command::new("/bin/kill").arg("-9").args(&engine).status();
    assert!(killed.unwrap().success());
    w.sees(&["Something broke: signal: 9 (SIGKILL).", "I try again."]);
    // Only until the engine is back.
    w.sees_no_more("Something broke");
    let given = || place.git(&["branch", "--list", "hx/*"]);
    place.until("a branch", || !given().is_empty());
    let lost = |(_, end): &(String, SessionEnd)| *end == SessionEnd::Lost;
    let ends = [place.ends("t1"), place.ends("t2")].concat();
    assert!(ends.iter().any(lost), "{ends:?}");
    assert_eq!(given(), "hx/add-an-export-of-the");
    // The window can be closed and opened again.
    w.leaves();
    let w = Window::open(&place);
    w.sees(&["Both checks pass."]);
    ends_it(&place, w);
}

#[test]
fn a_proof_in_an_empty_folder_arrives_as_a_folder() {
    let place = Place::new("proof");
    let w = walk(&place, "proof", &["ChatGPT"]);
    w.sees(&["It is in the folder shop-prove-that-the-sum-of. Your files are as you left them."]);
    let folder = place.top().join("shop-prove-that-the-sum-of");
    let step = |n| fs::read_to_string(folder.join(format!("step-{n}.txt"))).unwrap();
    assert!(step(1).contains("n = 2a") && step(2).contains("2(a + b)"));
    assert_eq!(fs::read_dir(place.project()).unwrap().count(), 0);
    assert_eq!(
        place.ends("t2"),
        [("codex-1".to_string(), SessionEnd::Ended)]
    );
    let steps = "Steps there: step-1.txt step-2.txt";
    assert_eq!(place.results("t2.1"), [("o1".into(), steps.into())]);
    ends_it(&place, w);
}

#[test]
fn a_text_needs_no_instrument() {
    let place = Place::new("text");
    let mut w = walk(&place, "text", &[]);
    let none = "No instrument: the keeper decides by itself.";
    w.sees(&[
        none,
        "It is in the folder shop-write-a-short-story-about.",
        "tell me what she says",
    ]);
    // The keeper goes on after it gave something.
    w.types("She wants a cat in it.\r");
    let screen = w.sees(&[
        none,
        "It is in the folder shop-write-a-short-story-about-2.",
    ]);
    assert!(!screen.contains("Last result"), "{screen}");
    let story = |folder: &str| fs::read_to_string(place.top().join(folder).join("story.txt"));
    assert!(!story("shop-write-a-short-story-about")
        .unwrap()
        .contains("cat"));
    assert!(story("shop-write-a-short-story-about-2")
        .unwrap()
        .contains("cat"));
    let measured = |v: &Version| !v.measures.is_empty();
    assert!(!place.with_ledger(versions).iter().any(measured));
    ends_it(&place, w);
}

#[test]
fn an_instrument_waits_for_the_keeper_and_a_page_shows_it() {
    let place = Place::new("scarce");
    let mut w = walk(&place, "scarce", &["ChatGPT"]);
    place.until("the Mac is kept awake", || place.is_kept_awake());
    let screen = w.sees(&["It is in the folder", "Page: http://localhost:"]);
    let result = "12.5 s, after 2 questions";
    assert_eq!(place.results("t1.1"), [("o1".into(), result.into())]);
    // Nothing but the page is left: the Mac may go to sleep.
    place.until("the Mac may sleep", || !place.is_kept_awake());
    let port = screen.split("localhost:").nth(1).unwrap();
    let port: String = port.chars().take_while(char::is_ascii_digit).collect();
    let page = || {
        let mut get = Command::new("/usr/bin/curl");
        get.args(["-s", "--noproxy", "*", &format!("http://localhost:{port}")]);
        String::from_utf8(get.output().unwrap().stdout).unwrap()
    };
    assert_eq!(page(), "Results: t1.1\n");
    // Stopping the agents leaves it online.
    w.chooses("Stop");
    w.sees(&["Stopped. Enter goes on."]);
    assert_eq!(page(), "Results: t1.1\n");
    ends_it(&place, w);
    assert_eq!(page(), "");
}

#[test]
fn what_goes_wrong_costs_no_work() {
    let place = Place::new("mishaps");
    let mut w = walk(&place, "mishaps", &["Claude", "ChatGPT", "Antigravity"]);
    w.sees(&[
        "It is in the folder shop-raise-the-number-in-n.",
        "Instrument 2, since ",
    ]);

    // A limit behind a refused tool: the task goes on with the other account of the model.
    let ends = place.ends("t1");
    let how: Vec<SessionEnd> = ends.iter().map(|(_, end)| *end).collect();
    assert_eq!(how, [SessionEnd::Limit, SessionEnd::Ended]);
    assert!(ends.iter().all(|(a, _)| a.starts_with("claude")) && ends[0].0 != ends[1].0);
    // What was measured is what arrives, and not what the worker made of it afterwards.
    assert_eq!(place.results("t2.1"), [("o1".into(), "6".into())]);
    assert_eq!(place.results("t2.2"), []);
    let given = fs::read_to_string(place.top().join("shop-raise-the-number-in-n/n"));
    assert_eq!(given.unwrap(), "6\n");
    // The instrument breaks on a version: that is its result.
    let broken = "failed, exit code 1: cat: ";
    assert!(
        place.results("t3.1")[0].1.starts_with(broken),
        "{:?}",
        place.results("t3.1")
    );
    // The new instrument measures what a worker made that was at work all the time.
    let last = place
        .with_ledger(versions)
        .into_iter()
        .rfind(|v| v.task == "t1");
    assert_eq!(
        place.results(&last.unwrap().id),
        [("o2".into(), "5 of 6".into())]
    );

    w.chooses("Instrument");
    w.sees(&["The number in n, out of 6."]);
    w.types("\r");
    w.sees(&["What changed since instrument 1", "+echo \"$n of 6\""]);
    w.types("\x1b");
    w.sees(&["look", "back"]);
    w.types("\x1b");
    w.sees(&["The keeper, "]);
    ends_it(&place, w);
}

/// Without a terminal, in a folder that is no project, and with parts missing: one sentence, and
/// nothing is made.
#[test]
fn hx_says_in_one_sentence_why_it_does_not_open() {
    let place = Place::new("text");
    let out = place.hx().stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(said, "hx needs a terminal.\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(!place.root().exists());
}
