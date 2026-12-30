//! A goal from the typed word `hx` to the branch in the owner's project, as the owner does it: in
//! a terminal, with the real `hx`, git and instrument. Only the three vendor tools are stubs
//! (`alpha_walks/tool.sh`), so nothing here needs an account, a model or the network.
//!
//! [`Walk`] gets a folder of `alpha_walks/` and nothing else: the goal, the project, and what each
//! agent does. That unlike goals take the same way shows that nothing in hx knows the kind.
//!
//! `HX_WALK_SHOW=1 cargo test -p hx-cli --test alpha_walk -- --nocapture <name>` prints each screen.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::mem::take;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hx_bench::records::{is_engine_running, open_verified_ledger};
use hx_core::keeper::{
    calls, in_use, instruments, sessions, versions, SessionEnd, SessionState, GOAL,
};
use hx_core::{load_charter, CharterState, Ledger};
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
    /// What the terminal says when it is asked about itself.
    answers: Vec<u8>,
    /// It was told to say when Shift is held with Enter.
    tells_keys_apart: bool,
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
                    // It can tell Shift and Enter from Enter, as iTerm2 and others can.
                    b'u' if inside == "?" => self.answers.extend(b"\x1b[?0u"),
                    b'u' if inside == ">1" => self.tells_keys_apart = true,
                    b'u' if inside.starts_with('<') => self.tells_keys_apart = false,
                    b'c' if inside.is_empty() => self.answers.extend(b"\x1b[?62c"),
                    // Back to the screen of the shell, which the other tools use.
                    b'l' if inside == "?1049" => {
                        *self = Self {
                            rest: take(&mut self.rest),
                            answers: take(&mut self.answers),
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
        let mut back = from.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n @ 1..) = from.read(&mut bytes) {
                let mut screen = to.lock().unwrap();
                screen.take(&bytes[..n]);
                let _ = back.write_all(&take(&mut screen.answers));
            }
        });
        Self { keys, screen, hx }
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().text()
    }

    /// The screen once it shows all of `words`. A sentence may be broken into lines, and stand in
    /// one of two columns.
    fn sees(&self, words: &[&str]) -> String {
        let start = Instant::now();
        let mut before = String::new();
        loop {
            let text = self.text();
            if text != before && std::env::var_os("HX_WALK_SHOW").is_some() {
                eprintln!("{}\n{text}\n", "=".repeat(SIZE.0));
            }
            let halves = text.lines().map(|l| l.split_once(" │").unwrap_or((l, "")));
            let (left, right): (Vec<&str>, Vec<&str>) = halves.unzip();
            let flat = left.iter().chain(&right).flat_map(|l| l.split_whitespace());
            let flat = flat.collect::<Vec<_>>().join(" ");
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

    /// Presses the mouse on these words.
    fn clicks(&mut self, words: &str) {
        let screen = self.sees(&[words]);
        let place = |(y, l): (usize, &str)| Some((y, l[..l.find(words)?].chars().count()));
        let (y, x) = screen.lines().enumerate().find_map(place).unwrap();
        let (x, y) = (x + 1, y + 1);
        self.types(&format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m"));
    }

    /// Takes this row of the settings.
    fn chooses(&mut self, entry: &str) {
        self.clicks("Settings");
        let all = self.sees(&["enter do it", entry]);
        let mut rows = all.lines().map(str::trim);
        let mut rows = rows.by_ref().skip_while(|l| !l.starts_with("Keeper "));
        let mut row = rows.position(|l| l.starts_with(entry)).unwrap();
        // It is the last one, also when another row comes before the keys do.
        if entry.starts_with("Leave") {
            row += 9;
        }
        self.types(&"\x1b[B".repeat(row));
        self.types("\r");
    }

    fn leaves(mut self) {
        self.chooses("Leave, work goes on");
        let start = Instant::now();
        while self.hx.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < LONG, "still open:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(50));
        }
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

/// A computer of its own in a temporary folder: a home, the tools, a project and the folder of hx.
struct Place {
    dir: TempDir,
    /// The folder of hx in it.
    root: &'static str,
}

/// Where hx keeps its files when nobody says another place.
const USUAL: &str = "home/.hx";

fn story(name: &str) -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.join("tests/alpha_walks").join(name)
}

fn copy(from: &Path, to: &Path) {
    let done = Command::new("/bin/cp").arg("-R").args([from, to]).status();
    assert!(done.unwrap().success());
}

type Login = (Vec<String>, BTreeMap<String, String>);

/// The program that launchd starts at login, and its environment.
fn read_agent(file: &Path) -> Login {
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil.args(["-convert", "json", "-o", "-"]);
    let out = plutil.arg(file).output().unwrap();
    let mut file: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let program = file["ProgramArguments"].take();
    let vars = file["EnvironmentVariables"].take();
    let program = serde_json::from_value(program).unwrap();
    (program, serde_json::from_value(vars).unwrap())
}

/// The same for systemd, whose line is one for a shell when each `$$` is a `$`. No path of a walk
/// has another sign that is written in another way there.
fn read_unit(file: &Path) -> Login {
    let unit = fs::read_to_string(file).unwrap();
    let all = |key: &str| {
        let lines = unit.lines().filter_map(|l| l.strip_prefix(key));
        lines.map(str::to_string).collect::<Vec<_>>()
    };
    // Else what it started would end with it.
    assert_eq!(all("KillMode="), ["process"]);
    let vars = all("Environment=").into_iter();
    let var = |v: String| {
        v.trim_matches('"')
            .split_once('=')
            .map(|(n, v)| (n.to_string(), v.to_string()))
    };
    let start = all("ExecStart=").concat().replace("$$", "$");
    let program = ["/bin/sh", "-c", &start].map(str::to_string).into();
    (program, vars.filter_map(var).collect())
}

impl Place {
    fn new(name: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let place = Self { dir, root: "hx" };
        for folder in ["home", "tools"] {
            fs::create_dir(place.top().join(folder)).unwrap();
        }
        // The owner uses Claude on this computer already.
        fs::create_dir(place.top().join("home/.stub-claude")).unwrap();
        fs::write(place.top().join("home/.stub-claude/signed-in"), "").unwrap();
        for tool in ["claude", "codex", "agy"] {
            copy(&story("tool.sh"), &place.top().join("tools").join(tool));
        }
        // Only Linux has this name for it, and not every one has somebody who listens to it.
        copy(
            &story("awake.sh"),
            &place.top().join("tools/systemd-inhibit"),
        );
        // Nothing may show on the screen of whoever runs the tests. hx finds these as it finds the tools.
        for shows in ["osascript", "notify-send"] {
            copy(&story("notify.sh"), &place.top().join("tools").join(shows));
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
        self.top().join(self.root)
    }

    /// `hx` in the project.
    fn hx(&self) -> Command {
        let mut hx = Command::new(env!("CARGO_BIN_EXE_hx"));
        let tools = self.top().join("tools");
        hx.current_dir(self.project())
            .env("HOME", self.top().join("home"))
            .env("HX_ROOT", self.root())
            .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
            .env("HX_TOOL_DIR", tools)
            .env("TERM", "xterm-256color")
            // hx takes it out of the way of the tools.
            .env("ANTHROPIC_API_KEY", "none");
        if self.root == USUAL {
            hx.env_remove("HX_ROOT");
        }
        hx
    }

    fn login_file(&self) -> PathBuf {
        self.top().join(match cfg!(target_os = "macos") {
            true => "home/Library/LaunchAgents/dev.swarmness.hx.plist",
            false => "home/.config/systemd/user/default.target.wants/dev.swarmness.hx.service",
        })
    }

    /// What the computer does when the owner logs in: it starts what the file says, and gives it little
    /// more than what stands there.
    fn log_in(&self) {
        let (program, vars) = match cfg!(target_os = "macos") {
            true => read_agent(&self.login_file()),
            false => read_unit(&self.login_file()),
        };
        let tools = self.top().join("tools").display().to_string();
        assert!(vars["PATH"].starts_with(&tools), "only stand-ins");
        let mut login = Command::new(&program[0]);
        login
            .args(&program[1..])
            .env_clear()
            .env("HOME", self.top().join("home"))
            .envs(vars);
        assert!(login.status().unwrap().success());
    }

    /// Ends every process of this place at once, as a restart of the computer does.
    fn restart(&self) {
        let mut kill = Command::new("/usr/bin/pkill");
        let _ = kill.args(["-9", "-f"]).arg(self.top()).status();
        self.until("everything has ended", || self.processes("").is_empty());
    }

    /// What the page of the owner says at this port; nothing when it is offline.
    fn page(&self, port: &str) -> String {
        let mut get = Command::new("/usr/bin/curl");
        get.args(["-s", "--noproxy", "*", &format!("http://localhost:{port}")]);
        String::from_utf8(get.output().unwrap().stdout).unwrap()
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

    /// The results of a version, each with the set of the instrument that gave it.
    fn results(&self, id: &str) -> Vec<(String, String)> {
        let all = self.with_ledger(calls).into_iter();
        let its = all.filter(|c| c.version.as_deref() == Some(id));
        its.map(|c| (c.set.clone(), c.result())).collect()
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

    /// The notifications up to now: the last two words of each, the title and the text.
    fn shown(&self) -> String {
        fs::read_to_string(self.top().join("tools/shown")).unwrap_or_default()
    }

    /// Whether a program that has ended was left for the engine to take note of.
    fn has_zombie(&self) -> bool {
        let engine = self.processes("_engine").concat();
        let mut ps = Command::new("/bin/ps");
        let all = ps.args(["-axo", "ppid=,stat="]).output().unwrap().stdout;
        let all = String::from_utf8(all).unwrap();
        let mut all = all.lines().filter_map(|l| l.trim().split_once(' '));
        all.any(|(parent, state)| parent == engine && state.trim().starts_with('Z'))
    }

    /// Whether the engine keeps the computer from going to sleep.
    fn is_kept_awake(&self) -> bool {
        let engine = self.processes("_engine").concat();
        let mut pgrep = Command::new("/usr/bin/pgrep");
        let found = match cfg!(target_os = "macos") {
            true => pgrep.args(["-f", &format!("caffeinate -i -w {engine}$")]),
            false => pgrep.args(["-P", &engine, "-f", "systemd-inhibit --what=idle .* cat$"]),
        };
        let found = found.output().unwrap();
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

/// What stands in the chat before the first words.
const FIRST_WORDS: &str = "Tell me what you want to do.";

/// The first start: connects accounts, starts the goal without a talk, and stays at the window.
fn walk(place: &Place, name: &str, add: &[&str]) -> Window {
    let mut w = connect(place, add);
    say_goal(&mut w, name);
    w
}

/// Turns on the account that this computer has anyway, adds others, and goes on.
fn connect(place: &Place, add: &[&str]) -> Window {
    let mut w = Window::open(place);
    // The tool has said how much of it is left.
    w.sees(&[
        "Which accounts may I use?",
        "signed in without hx",
        "space turn on",
        "80 % left",
        "no limit",
    ]);
    w.types(" ");
    w.sees(&["Claude 1 on", "enter go on", "space turn off"]);
    for account in add {
        let number = if *account == "Claude" { 2 } else { 1 };
        adds(&mut w, account, number);
    }
    w.types("\r");
    w.sees(&[FIRST_WORDS]);
    w
}

/// Adds an account of this vendor: it is on, and the chosen one.
fn adds(w: &mut Window, vendor: &str, number: usize) {
    w.types("a");
    w.sees(&["Add an account", "opens its sign-in"]);
    let down = match vendor {
        "Claude" => 0,
        "ChatGPT" => 1,
        _ => 2,
    };
    w.types(&"\x1b[B".repeat(down));
    w.types("\r");
    w.sees(&["hx does not see your password.", "asks you to sign in."]);
    w.sees(&[&format!("{vendor} {number} is connected.")]);
    w.sees(&["space turn off"]);
}

fn say_goal(w: &mut Window, name: &str) {
    let goal = fs::read_to_string(story(name).join("goal.txt")).unwrap();
    w.types(&format!("/start {}\r", goal.trim()));
}

fn ends_it(place: &Place, mut w: Window) {
    w.chooses("End this, start something new");
    w.sees(&[FIRST_WORDS]);
    place.until("the engine has ended", || !is_engine_running(&place.home()));
    let (state, _) = place.with_ledger(|l| load_charter(l, GOAL));
    assert_eq!(state, CharterState::Ended);
    place.until("the parent has ended", || {
        place.processes("_goal").is_empty()
    });
    let live = |s: &hx_core::keeper::Session| s.state == SessionState::Started;
    assert!(!place.with_ledger(sessions).iter().any(live));
    w.chooses("Leave");
    assert!(w.hx.wait().unwrap().success());
    // With a folder of its own hx leaves the login alone.
    assert_eq!(place.login_file().exists(), place.root == USUAL);
}

/// The port of the page. In a small window only the settings have room for its address.
fn port_of(w: &mut Window) -> String {
    w.clicks("Settings");
    let screen = w.sees(&["Open the dashboard http://localhost:"]);
    w.types("\x1b");
    // What is typed right after it would be read as one key with it.
    w.sees_no_more("enter do it");
    let after = screen.split("localhost:").nth(1).unwrap();
    after.chars().take_while(char::is_ascii_digit).collect()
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
    let done = "It is on branch hx/add-an-export-of-the.";
    w.sees(&[done, "Both checks pass."]);
    // This terminal does not say that the owner looks. What the keeper only said called nobody, and a
    // program that fails holds up nothing.
    place.until("a notification", || !place.shown().is_empty());
    assert_eq!(place.shown(), "hx: shop | There is a result.\n");
    place.until("its program is gone", || !place.has_zombie());
    // What came of it can be read here.
    w.clicks("It is on branch");
    w.sees(&["t3.1, since the start", "+ echo name,count"]);
    w.types("\x1b");
    w.sees(&[done]);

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
    // The version was kept for its call, before the worker had said anything: so it is the task.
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
    let mut w = walk(&place, "proof", &["ChatGPT"]);
    w.sees(&["It is in the folder shop-prove-that-the-sum-of."]);
    // The window stands in a folder that was made anew meanwhile.
    fs::remove_dir(place.project()).unwrap();
    fs::create_dir(place.project()).unwrap();
    w.clicks("It is in the folder");
    w.sees(&["t2.1, since the start 2 files, ", "step-2.txt +"]);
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

/// The owner writes a thought. The keeper asks, the goal takes shape, and the work begins when they
/// say so and not before.
#[test]
fn a_talk_becomes_a_goal_and_then_the_work_begins() {
    let place = Place::new("talk");
    place.make_repository();
    let mut w = connect(&place, &[]);
    w.types("Something for Ana, she turns six.\r");
    w.sees(&[
        "› Something for Ana, she turns six.",
        "● What does she like?",
        "It is your turn.",
        "Goal A card for Ana ctrl+g opens it",
        "/start begin the work",
    ]);
    // Nobody works: the computer may go to sleep.
    place.until("the computer may sleep", || !place.is_kept_awake());
    let (state, _) = place.with_ledger(|l| load_charter(l, GOAL));
    assert_eq!(state, CharterState::Draft);
    // The talk is there again when the window was closed.
    w.chooses("Leave");
    assert!(w.hx.wait().unwrap().success());
    let mut w = Window::open(&place);
    w.sees(&["● What does she like?", "It is your turn."]);
    w.types("She loves boats.\r");
    w.sees(&["● Boats it is, in three lines.", "It is your turn."]);
    w.types("\x07");
    w.sees(&[
        "Goal A card for Ana",
        "▎ Three lines about boats.",
        "esc back",
    ]);
    w.types("\x1b");
    w.sees(&["esc esc rewind"]);
    w.types("Then go on!\r");
    w.sees(&["● Type /start, and the work begins.", "It is your turn."]);
    assert_eq!(place.with_ledger(versions), []);

    // The project changed since the talk began.
    fs::write(place.project().join("name.txt"), "Mum\n").unwrap();
    place.git(&["commit", "-q", "-a", "-m", "Another name"]);
    w.types("/start");
    w.sees(&[
        "/start begins the work with the goal as it stands",
        "enter begin the work",
    ]);
    w.types("\r");
    w.sees(&[
        "› /start ⎿ The work began.",
        "It is on branch hx/a-card-for-ana-three.",
    ]);
    let card = place.git(&["show", "hx/a-card-for-ana-three:card.txt"]);
    assert_eq!(card, "A boat.\nTwo boats.\nThe sea.\nMum");
    let (state, goal) = place.with_ledger(|l| load_charter(l, GOAL));
    assert_eq!(state, CharterState::Active);
    assert_eq!(goal, "# A card for Ana\n\nThree lines about boats.\n");
    // One session stayed for the whole talk, and could start nothing.
    let mut keepers = place.with_ledger(sessions);
    keepers.retain(|s| s.task.is_none());
    assert_eq!(keepers[0].end, Some(SessionEnd::Stopped));
    let why = keepers[1].why.as_deref();
    assert_eq!(why, Some("the owner has started the goal"));
    let home = place.home();
    let work = place.root().join("work");
    let own = work.join(home.strip_prefix(place.root().join("goals")).unwrap());
    let refused = fs::read_to_string(own.join("keeper/refused")).unwrap();
    assert!(refused.contains("the work has not begun"), "{refused}");
    ends_it(&place, w);
}

/// The owner changes the goal in the middle of the work. The workers stop, what is measured is measured
/// to its end, and the work goes on from what is there.
#[test]
fn a_goal_is_changed_and_nothing_that_was_measured_is_lost() {
    let place = Place::new("change");
    let mut w = walk(&place, "change", &["ChatGPT"]);
    w.sees(&["1 worker is on it."]);
    let port = port_of(&mut w);
    let is_online = || place.page(&port) == "The page is online.\n";
    place.until("the page is online", is_online);
    let is_measured = || place.with_ledger(calls).iter().any(|c| c.end.is_some());
    place.until("a call", || !place.with_ledger(calls).is_empty());
    place.until("the first worker is done", || {
        let all = place.with_ledger(sessions);
        let mut live = all.iter().filter(|s| s.state == SessionState::Started);
        live.next().is_some_and(|s| s.task.as_deref() == Some("t2")) && live.next().is_none()
    });

    // One finds it with the first letter.
    w.types("/");
    w.sees(&[
        "/goal stops the workers, and we change the goal together",
        "Measurements and instruments stay.",
        "enter write it out",
    ]);
    w.types("\r");
    w.sees(&["enter change the goal"]);
    w.types("\r");
    w.sees(&[
        "› /goal ⎿ The work stopped. Measurements and instruments stay.",
        "It is your turn. Tell me what should change.",
        "Goal Make the answer cost less time",
        "/start go on with the work",
    ]);
    let live = |s: &hx_core::keeper::Session| s.state == SessionState::Started;
    place.until("nobody is at work", || {
        !place.with_ledger(sessions).iter().any(live)
    });
    assert_eq!(place.ends("t2")[0].1, SessionEnd::Stopped);
    let kept = |id: &str| place.with_ledger(versions).iter().any(|v| v.id == id);
    place.until("its work is kept", || kept("t2.1"));

    // The call goes on to its end, and wakes nobody.
    assert!(!is_measured() && is_online());
    let before = place.with_ledger(sessions).len();
    fs::write(place.top().join("home/machine-is-on"), "").unwrap();
    place.until("the result", is_measured);
    assert_eq!(place.results("t1.1"), [("o1".into(), "41 steps".into())]);
    w.sees(&["It is your turn. Tell me what should change."]);
    assert_eq!(place.with_ledger(sessions).len(), before);

    w.types("It has to be even.\r");
    w.sees(&[
        "● The 41 steps still count for the time.",
        "It is your turn.",
        "Goal, changed Make the answer",
    ]);
    let (state, _) = place.with_ledger(|l| load_charter(l, GOAL));
    assert_eq!(state, CharterState::Draft);
    // The talk is there again when the window was closed.
    w.chooses("Leave");
    assert!(w.hx.wait().unwrap().success());
    let mut w = Window::open(&place);
    w.sees(&[
        "● The 41 steps still count",
        "Goal, changed Make the answer",
    ]);
    w.types("/start");
    w.sees(&["/start goes on with the goal as it stands now"]);
    w.types("\r");
    w.sees(&[
        "› /start ⎿ The work goes on.",
        "It is in the folder shop-make-the-answer-cost-less.",
    ]);
    let goal = "Make the answer cost less time on the big machine.\n\nIt has to be even.\n";
    let started = (CharterState::Active, goal.to_string());
    assert_eq!(place.with_ledger(|l| load_charter(l, GOAL)), started);
    let folder = place.top().join("shop-make-the-answer-cost-less");
    assert_eq!(fs::read_to_string(folder.join("answer")).unwrap(), "40\n");
    assert_eq!(place.results("t3.1"), [("o1".into(), "40 steps".into())]);

    // Who changes their mind types two words, and all is as it was.
    w.types("/goal\r");
    w.sees(&["It is your turn. Tell me what should change."]);
    w.types("/start\r");
    w.sees_no_more("It is your turn.");
    w.sees(&["It is in the folder shop-make-the-answer-cost-less."]);
    assert_eq!(place.with_ledger(|l| load_charter(l, GOAL)), started);
    let all = place.with_ledger(versions);
    assert_eq!(all.iter().filter(|v| v.id == "t0").count(), 1);
    assert!(is_online());
    ends_it(&place, w);
}

/// The words, the image and the name of the file arrive together, and nothing else does.
#[test]
fn a_goal_begins_with_an_image_and_the_name_of_a_file() {
    let place = Place::new("text");
    fs::write(place.project().join("first-try.txt"), "x").unwrap();
    let picture = place.top().join("a sketch.png");
    fs::write(&picture, "picture").unwrap();
    let mut w = connect(&place, &[]);
    w.types("/start ");
    let drops = |w: &mut Window| {
        let path = picture.display().to_string().replace(' ', "\\ ");
        w.types(&format!("\x1b[200~{path}\x1b[201~"));
    };
    drops(&mut w);
    w.types(", ");
    drops(&mut w);
    w.sees(&["[image 1], [image 2]"]);
    w.types(&"\x7f".repeat("[image 2]".len()));
    w.types("a story as in @ftry");
    w.sees(&["enter select", "first-try.txt"]);
    w.types("\r");
    w.sees(&["enter begin the work"]);
    w.types("\r");
    let said = "[image 1], a story as in @first-try.txt";
    w.sees(&["Chat", &format!("› {said}")]);
    let (_, goal) = place.with_ledger(|l| load_charter(l, GOAL));
    assert_eq!(goal, said);
    let kept = fs::read_dir(place.home().join("images")).unwrap();
    let kept: Vec<_> = kept.map(|e| e.unwrap().path()).collect();
    assert_eq!(kept, [place.home().join("images/1.png")]);
    assert_eq!(fs::read(&kept[0]).unwrap(), b"picture");
    ends_it(&place, w);
}

/// Its own tool signs it out. The next one takes its number, and its name is there again.
#[test]
fn an_account_is_removed() {
    let place = Place::new("text");
    let mut w = connect(&place, &[]);
    w.clicks("Accounts");
    w.sees(&["space turn off", "esc back"]);
    adds(&mut w, "Claude", 2);
    let accounts = place.root().join("accounts");
    assert!(accounts.join("claude-2/signed-in").exists());
    w.types("r");
    w.sees(&["enter save"]);
    w.types("work\r");
    w.sees(&["Claude work", "space turn off"]);
    let names = place.root().join("names.json");
    place.until("the name is remembered", || names.exists());
    w.types("x");
    w.sees(&["Remove Claude work?", "Keep it", "Remove it"]);
    w.types("\x1b[C\r");
    w.sees(&["Claude work is removed."]);
    w.sees_no_more("Claude work ");
    assert!(!accounts.join("claude-2").exists());
    adds(&mut w, "Claude", 2);
    w.sees(&["Claude work"]);
    let has_address = |file: &Path| fs::read_to_string(file).unwrap().contains("me@");
    assert!(!has_address(&names) && !has_address(&accounts.join("claude-2.json")));
    w.types("\x1b");
    w.sees(&[FIRST_WORDS]);
    w.chooses("Leave");
    assert!(w.hx.wait().unwrap().success());
}

#[test]
fn a_text_needs_no_instrument() {
    let place = Place::new("text");
    let mut w = connect(&place, &[]);
    w.chooses("Keeper");
    w.sees(&["Who is the keeper?", "‹ Any account ›"]);
    w.types("\x1b[C");
    w.sees(&["‹ Claude ›", "Model The usual one"]);
    w.types("\x1b[B\x1b[C");
    w.sees(&["Model ‹ Big 5 ›"]);
    w.types("\x1b[B\x1b[C");
    w.sees(&["Effort ‹ low ›"]);
    w.types("\r");
    w.sees(&["Settings Keeper Claude, big, low"]);
    say_goal(&mut w, "text");
    // The terminal says that the owner looks: nothing calls them.
    w.types("\x1b[I");
    let looks = || place.home().join("looked-at").exists();
    w.sees(&["› Write a short story about a lighthouse"]);
    place.until("the sign of the window", looks);
    w.sees(&[
        "It is in the folder shop-write-a-short-story-about.",
        "tell me what she says",
    ]);
    // The keeper goes on after it gave something.
    w.types("She wants a cat in it.\r");
    let screen = w.sees(&["It is in the folder shop-write-a-short-story-about-2."]);
    assert!(!screen.contains("Last result"), "{screen}");
    w.clicks("Settings");
    let screen = w.sees(&["enter do it"]);
    assert!(!screen.contains("Instruments"), "{screen}");
    let story = |folder: &str| fs::read_to_string(place.top().join(folder).join("story.txt"));
    assert!(!story("shop-write-a-short-story-about")
        .unwrap()
        .contains("cat"));
    assert!(story("shop-write-a-short-story-about-2")
        .unwrap()
        .contains("cat"));
    assert_eq!(place.with_ledger(calls), []);
    let mut keepers = place.with_ledger(sessions);
    keepers.retain(|s| s.task.is_none());
    let is_chosen = |s: &hx_core::keeper::Session| {
        s.model.as_deref() == Some("big") && s.effort.as_deref() == Some("low")
    };
    assert!(keepers.iter().all(is_chosen), "{keepers:?}");
    w.types("\x1b[O");
    place.until("the sign is gone", || !looks());
    assert_eq!(place.shown(), "");
    ends_it(&place, w);
}

/// Esc stops the keeper, twice goes back, and Shift with Enter is a new line.
#[test]
fn the_owner_stops_the_keeper_and_says_it_in_other_words() {
    let place = Place::new("back");
    let mut w = walk(&place, "back", &[]);
    // What it does is there while it does it: in one line, and step by step with Ctrl+O.
    w.sees(&["● At work: 1 command, 1 file changed ⎿ Edited sea.txt"]);
    w.types("\x0f");
    w.sees(&[
        "● Ran ls ⎿ sea.txt ● Edited sea.txt +1 −1 ⎿ - grey + blue",
        "The keeper is thinking.",
        ", 1.2k tokens",
        "esc stop",
    ]);
    w.types("\x1b");
    w.sees(&[
        "I stopped thinking. Tell me how to go on.",
        "esc esc rewind",
    ]);
    w.types("\x1b\x1b");
    w.sees(&["Rewind to", "The goal › (current)"]);
    w.types("\x1b[A\r");
    w.sees(&[
        "To the point before you said this:",
        "› 1. Rewind to this message",
    ]);
    w.types("\r");
    w.sees(&["enter go on from here", "shift+enter new line"]);
    assert!(w.screen.lock().unwrap().tells_keys_apart);
    w.types("\x1b[13;2uIt has to rhyme.\r");
    w.sees(&[
        "It rhymes now.",
        "› Write a poem about the sea. It has to rhyme.",
    ]);
    let mut all = place.with_ledger(sessions);
    all.retain(|s| s.task.is_none());
    let ends: Vec<_> = all.iter().take(2).map(|s| s.end).collect();
    assert_eq!(ends[0], Some(SessionEnd::Interrupted));
    ends_it(&place, w);
}

#[test]
fn a_call_and_a_queue_wake_the_keeper_and_a_page_shows_it() {
    let place = Place::new("scarce");
    let mut w = walk(&place, "scarce", &["ChatGPT"]);
    // The worker has gone, and its call goes on until the owner has switched the machine on.
    let used = || {
        let all = place.with_ledger(instruments);
        let used = in_use(&all).into_iter().map(|o| o.name.clone());
        used.collect::<Vec<_>>().join(" ")
    };
    w.sees(&["An instrument is at work."]);
    assert_eq!(used(), "bench page queue");
    w.sees(&["Watching queue"]);
    assert!(place.is_kept_awake());
    fs::write(place.top().join("home/machine-is-on"), "").unwrap();
    w.sees(&[
        "It is in the folder",
        "Last result, t1.1: 42 steps in 12.5 s",
    ]);
    assert_eq!(used(), "bench page");
    w.sees_no_more("Watching");
    let result = "42 steps in 12.5 s";
    assert_eq!(place.results("t1.1"), [("o1".into(), result.into())]);
    // Nothing but the page is left: the computer may go to sleep.
    place.until("the computer may sleep", || !place.is_kept_awake());
    let port = port_of(&mut w);
    let page = || place.page(&port);
    assert_eq!(page(), "Results: t1.1\n");
    // It goes with Stop, after its own last words, and is back at the same address.
    w.chooses("Stop");
    w.sees(&["Stopped. Enter goes on."]);
    w.sees_no_more("localhost");
    place.until("the engine has ended", || !is_engine_running(&place.home()));
    assert_eq!(page(), "");
    let home = place.home();
    let work = place.root().join("work");
    let work = work.join(home.strip_prefix(place.root().join("goals")).unwrap());
    let closed = work.join("keeper/instruments/page/data/closed");
    let closed = || fs::read_to_string(&closed).unwrap();
    assert_eq!(closed(), "the page is closed\n");
    w.chooses("Go on");
    w.sees(&["Settings Dashboard"]);
    assert_eq!(port_of(&mut w), port);
    place.until("the page is back", || page() == "Results: t1.1\n");
    ends_it(&place, w);
    assert_eq!(page(), "");
    assert_eq!(closed(), "the page is closed\n".repeat(2));
}

/// The owner restarts the computer in the middle of a call, and logs in: nobody has to open a window.
#[test]
fn a_goal_goes_on_after_a_restart_of_the_computer() {
    let mut place = Place::new("scarce");
    place.root = USUAL;
    let mut w = walk(&place, "scarce", &["ChatGPT"]);
    w.sees(&["An instrument is at work.", "Settings Dashboard"]);
    let port = port_of(&mut w);
    w.leaves();
    place.restart();
    assert_eq!(place.page(&port), "");

    place.log_in();
    place.until("the page is back", || {
        place.page(&port).starts_with("Results:")
    });
    // The keeper hears of the call, and starts it again itself.
    let cut_off = ("o1".to_string(), "cut off: hx broke off".to_string());
    place.until("the second call", || place.results("t1.1").len() == 2);
    assert_eq!(place.results("t1.1")[0], cut_off);
    let engine = place.processes("_engine");
    place.log_in();
    place.until("one parent", || place.processes("_goal").len() == 1);
    assert_eq!(place.processes("_engine"), engine);

    // The window sets the file right again.
    let file = fs::read(place.login_file()).unwrap();
    fs::write(place.login_file(), "of another hx").unwrap();
    fs::write(place.top().join("home/machine-is-on"), "").unwrap();
    let mut w = Window::open(&place);
    w.sees(&["It is in the folder", "Settings Dashboard"]);
    assert_eq!(port_of(&mut w), port);
    assert_eq!(fs::read(place.login_file()).unwrap(), file);
    // Also an engine that the login has started finds the stand-in.
    place.until("a notification", || !place.shown().is_empty());
    assert_eq!(place.shown(), "hx: shop | There is a result.\n");

    // What is stopped or over stays so.
    let nothing_starts = || {
        place.until("the parent has ended", || {
            place.processes("_goal").is_empty()
        });
        place.log_in();
        assert!(place.processes("_goal").is_empty());
    };
    w.chooses("Stop");
    w.sees(&["Stopped. Enter goes on."]);
    nothing_starts();
    ends_it(&place, w);
    nothing_starts();
}

#[test]
fn what_goes_wrong_costs_no_work() {
    let place = Place::new("mishaps");
    let mut w = walk(&place, "mishaps", &["Claude", "ChatGPT", "Antigravity"]);
    w.sees(&["It is in the folder shop-raise-the-number-in-n."]);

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

    w.chooses("Instruments");
    w.sees(&["The number in n, out of 6."]);
    w.types("\r");
    w.sees(&["What changed since ", "+echo \"$n of 6\""]);
    w.types("\x1b");
    w.sees(&["look", "back"]);
    w.types("\x1b");
    w.sees(&["enter do it"]);
    w.types("\x1b");
    w.sees(&["tab next page"]);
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
