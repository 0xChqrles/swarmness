//! `hx` with no argument opens the window. Three hidden words run the processes behind it
//! (`docs/spec/processes.md`): `_goal` is the parent, which stays when the window
//! closes and starts `_engine` again when that breaks. `_engine` runs one goal.
//! `_login` starts the parents when the owner logs in, so that a restart of the computer ends no goal.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use hx_adapters::accounts::RealTools;
use hx_adapters::clock::SystemClock;
use hx_adapters::env::is_forbidden_api_key_var;
use hx_bench::common::{atomic_write_bytes, plain, BenchError, Result};
use hx_bench::engine::{Engine, RealDisk};
use hx_bench::goal::{check_place, find_goal};
use hx_bench::keeper_loop::{run_goal, KeeperConfig};
use hx_bench::notices::RealNotify;
use hx_bench::versions::project_of;
use hx_core::keeper::GoalFile;
use hx_tui::alpha::{run_window, Window};
use signal_hook::consts::{SIGINT, SIGTERM};

/// How the engine ends when another one has the goal.
const TAKEN: i32 = 3;
const AGAIN_AFTER: Duration = Duration::from_secs(10);
/// An engine that has run this long is well: what went wrong before is no trouble any more.
const IS_WELL: Duration = Duration::from_secs(60);

/// The exit code. `None`: these arguments mean nothing here.
pub fn run(args: &[OsString]) -> Option<i32> {
    let done = match args {
        [] => window(),
        [word] if word == "_login" => login(),
        [word, home] if word == "_goal" => parent(Path::new(home)),
        [word, home] if word == "_engine" => return Some(engine(Path::new(home))),
        _ => return None,
    };
    Some(match done {
        Ok(()) => 0,
        Err(words) => {
            eprintln!("{words}");
            1
        }
    })
}

// --- the window ----------------------------------------------------------------------------------

type Said = std::result::Result<(), String>;

fn window() -> Said {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return Err("hx only runs on a Mac and on Linux.".to_string());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("hx needs a terminal.".to_string());
    }
    if !beside("hx-ask-goal").is_ok_and(|p| p.is_file()) {
        return Err("hx-ask-goal is missing next to hx. Install hx again.".to_string());
    }
    let root = make_root().map_err(|e| format!("I could not make my own folder: {e}."))?;
    let here = env::current_dir().map_err(BenchError::from);
    let project = here.and_then(|here| project_of(&here));
    let project = project.map_err(|e| format!("I could not read this folder: {}.", plain(e)))?;
    check_place(&root, &project).map_err(plain)?;
    if find_goal(&root, &project).is_ok_and(|goal| goal.is_some()) {
        start_at_login();
    }
    run_window(Window {
        root,
        project,
        ensure_running: Box::new(|home| {
            // Also for a goal that began after the window had opened.
            start_at_login();
            start_parent(home)
        }),
    })
    .map_err(|e| e.to_string())
}

/// The folder of hx, and what the processes behind the window take over from this one: a temporary
/// folder that does not end with the owner's shell, and no API key.
fn make_root() -> io::Result<PathBuf> {
    let root = env::var_os("HX_ROOT").map(PathBuf::from);
    let usual = || Some(PathBuf::from(env::var_os("HOME")?).join(".hx"));
    let root = root.or_else(usual).ok_or(io::ErrorKind::NotFound)?;
    let tmp = root.join("tmp");
    DirBuilder::new().recursive(true).mode(0o700).create(tmp)?;
    let root = fs::canonicalize(root)?;
    env::set_var("TMPDIR", root.join("tmp"));
    for (name, _) in env::vars_os() {
        if is_forbidden_api_key_var(&name.to_string_lossy()) {
            env::remove_var(name);
        }
    }
    Ok(root)
}

/// A program of hx, in the real folder of this one.
fn beside(name: &str) -> io::Result<PathBuf> {
    Ok(fs::canonicalize(this_program()?)?.with_file_name(name))
}

/// Where this program is. After an update another one stands there, and that one is meant.
fn this_program() -> io::Result<PathBuf> {
    env::current_exe().map(where_it_was)
}

/// Linux writes " (deleted)" behind the name of a program that was replaced while it runs.
fn where_it_was(program: PathBuf) -> PathBuf {
    let name = program.file_name().map(|name| name.as_bytes());
    let name = name.and_then(|name| name.strip_suffix(b" (deleted)"));
    match name.map(|name| program.with_file_name(OsStr::from_bytes(name))) {
        Some(before) if !program.exists() => before,
        _ => program,
    }
}

fn start_parent(home: &Path) -> io::Result<()> {
    let log = open_log(home)?;
    let mut parent = Command::new(this_program()?)
        .arg("_goal")
        .arg(home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    // It usually outlives the window. When it does not, its end is taken note of.
    std::thread::spawn(move || parent.wait());
    Ok(())
}

// --- the login -----------------------------------------------------------------------------------

/// Has the computer start `hx _login` from the next login on. What cannot be written stops nothing.
fn start_at_login() {
    let home = env::var_os("HOME").filter(|_| env::var_os("HX_ROOT").is_none());
    let (Some(home), Ok(hx)) = (home, this_program()) else {
        return;
    };
    let (home, hx) = (Path::new(&home), hx.to_string_lossy());
    let var = |name: &str| env::var(name).ok();
    let write = |file: &Path, words: String| {
        if fs::read(file).ok().as_deref() != Some(words.as_bytes()) {
            let _ = atomic_write_bytes(file, words.as_bytes());
        }
    };
    if cfg!(target_os = "macos") {
        let file = home.join("Library/LaunchAgents/dev.swarmness.hx.plist");
        return write(&file, launch_agent(&hx, var));
    }
    let units = home.join(".config/systemd/user");
    write(&units.join(UNIT), systemd_unit(&hx, var));
    // systemd starts what this folder names. A link that is there stays.
    let wanted = units.join("default.target.wants");
    let _ = fs::create_dir_all(&wanted);
    let _ = symlink(Path::new("..").join(UNIT), wanted.join(UNIT));
}

const UNIT: &str = "dev.swarmness.hx.service";

/// At login there is no PATH of a shell, and the tools are found by it.
fn login_vars(var: impl Fn(&str) -> Option<String>) -> Vec<(&'static str, String)> {
    let vars = ["PATH", "LANG"].into_iter();
    vars.filter_map(|name| Some((name, var(name)?))).collect()
}

/// Without `KillMode` systemd would end what `_login` has started as soon as that is done, and all
/// agents together would share one limit on how many processes they are.
fn systemd_unit(hx: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let quoted = |text: &str| {
        let text = text.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{}\"", text.replace('%', "%%").replace('\n', "\\n"))
    };
    let vars = login_vars(var).into_iter();
    let vars = vars.map(|(name, value)| {
        let var = quoted(&format!("{name}={value}"));
        format!("Environment={var}\n")
    });
    let vars: String = vars.collect();
    // systemd takes no program with a quote in its path, and it reads a `$` in what it hands on.
    let hx = quoted(hx).replace('$', "$$");
    format!(
        r#"[Unit]
Description=Goes on with the open goals of hx

[Service]
Type=oneshot
ExecStart=/bin/sh -c 'exec "$$0" _login' {hx}
{vars}KillMode=process
TasksMax=infinity

[Install]
WantedBy=default.target
"#
    )
}

/// Without `AbandonProcessGroup` launchd would end what `_login` has started, and without a
/// `ProcessType` it would slow all of it down, also an instrument that measures a time.
fn launch_agent(hx: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let escaped = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;");
    let hx = escaped(hx);
    let vars = login_vars(var).into_iter().map(|(name, value)| {
        let value = escaped(&value);
        format!("<key>{name}</key><string>{value}</string>\n")
    });
    let vars: String = vars.collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
<key>Label</key><string>dev.swarmness.hx</string>
<key>ProgramArguments</key><array><string>{hx}</string><string>_login</string></array>
<key>RunAtLoad</key><true/>
<key>AbandonProcessGroup</key><true/>
<key>ProcessType</key><string>Interactive</string>
<key>EnvironmentVariables</key>
<dict>
{vars}</dict>
</dict>
</plist>
"#
    )
}

/// Starts the parent of every goal that is open and not stopped. A second parent of one goal ends
/// at once.
fn login() -> Said {
    let root = make_root().map_err(|e| e.to_string())?;
    let below = |dir: PathBuf| fs::read_dir(dir).into_iter().flatten().flatten();
    let projects = below(root.join("goals"));
    let homes = projects.flat_map(|project| below(project.path()));
    for home in homes.map(|home| home.path()) {
        if is_open(&root, &home) && !home.join("STOP").exists() {
            // One that cannot start keeps no other from it.
            let _ = start_parent(&home);
        }
    }
    Ok(())
}

fn is_open(root: &Path, home: &Path) -> bool {
    let open = || find_goal(root, &goal_file(home)?.project);
    open().is_ok_and(|open| open.as_deref() == Some(home))
}

// --- the parent ----------------------------------------------------------------------------------

fn log_file(home: &Path) -> PathBuf {
    home.join("log/engine.log")
}

fn open_log(home: &Path) -> io::Result<File> {
    fs::create_dir_all(home.join("log"))?;
    let mut options = OpenOptions::new();
    options.append(true).create(true).open(log_file(home))
}

fn parent(home: &Path) -> Said {
    // Closing the terminal must not end it.
    let _ = rustix::process::setsid();
    watch(home).map_err(|e| e.to_string())
}

/// Runs the engine until nothing is left to do.
fn watch(home: &Path) -> io::Result<()> {
    let alone = File::create(home.join("log/parent.lock"))?;
    if alone.try_lock().is_err() {
        return Ok(());
    }
    let trouble = home.join("log/trouble");
    loop {
        let log = open_log(home)?;
        let before = log.metadata()?.len();
        let mut engine = Command::new(this_program()?)
            .arg("_engine")
            .arg(home)
            .env("RUST_BACKTRACE", "0")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        let status = wait(&mut engine, &trouble)?;
        if matches!(status.code(), Some(0 | TAKEN)) {
            let _ = fs::remove_file(&trouble);
            return Ok(());
        }
        // On a full disk the sentence is missing, and the engine is still started again.
        let _ = fs::write(&trouble, what_broke(status, &log_file(home), before));
        sleep(AGAIN_AFTER);
    }
}

fn wait(engine: &mut Child, trouble: &Path) -> io::Result<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = engine.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= IS_WELL {
            let _ = fs::remove_file(trouble);
            return engine.wait();
        }
        sleep(Duration::from_millis(200));
    }
}

/// The sentence for the owner, from what the engine printed since `before`.
fn what_broke(status: ExitStatus, log: &Path, before: u64) -> String {
    let mut printed = Vec::new();
    let _ = File::open(log).and_then(|mut file| {
        file.seek(SeekFrom::Start(before))?;
        file.read_to_end(&mut printed)
    });
    let printed = String::from_utf8_lossy(&printed);
    let mut lines = printed.lines().map(str::trim).rev();
    // A panic ends with advice for programmers.
    let last = lines.find(|l| !l.is_empty() && !l.starts_with("note: "));
    let ended = status.to_string();
    let last = last.unwrap_or(&ended).trim_end_matches('.');
    let log = log.display();
    format!("Something broke: {last}. It is written in {log}. I try again.")
}

// --- the engine ----------------------------------------------------------------------------------

fn engine(home: &Path) -> i32 {
    match run_engine(home) {
        Ok(()) => 0,
        Err(BenchError::SupervisorAlreadyRunning) => TAKEN,
        Err(e) => {
            eprintln!("{}", plain(e));
            1
        }
    }
}

fn run_engine(home: &Path) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    // `<root>/goals/<name>/<n>`, and the same below `<root>/work` for the agents.
    let root = home.ancestors().nth(3).unwrap_or(home);
    let place = home.strip_prefix(root.join("goals")).unwrap_or(home);
    let work = root.join("work").join(place);
    let mut engine = start(home)?.with_keeper(KeeperConfig {
        root: root.to_path_buf(),
        work,
        project: goal_file(home)?.project,
        tools: Arc::new(RealTools {
            root: root.to_path_buf(),
        }),
        ask_program: beside("hx-ask-goal")?,
        notify: Box::new(RealNotify),
    })?;
    run_goal(&mut engine, &stop)
}

fn goal_file(home: &Path) -> Result<GoalFile> {
    Ok(serde_json::from_slice(&fs::read(home.join("goal.json"))?)?)
}

fn start(home: &Path) -> Result<Engine> {
    let mut tries = 0;
    loop {
        let started = Engine::start(home, Arc::new(SystemClock), Arc::new(RealDisk));
        tries += 1;
        match started {
            // A window that writes holds the lock for a moment.
            Err(BenchError::SupervisorAlreadyRunning) if tries < 3 => {
                sleep(Duration::from_secs(1));
            }
            started => return started,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    #[test]
    fn the_unit_for_systemd_holds_any_path() {
        let path = r#"/a "b"/50%\bin:/usr/bin"#;
        let vars = |name: &str| (name == "PATH").then(|| path.to_string());
        let unit = systemd_unit("/R&D $5%/hx", vars);
        let lines: Vec<&str> = unit.lines().collect();
        let start = r#"ExecStart=/bin/sh -c 'exec "$$0" _login' "/R&D $$5%%/hx""#;
        assert!(lines.contains(&start), "{unit}");
        let var = r#"Environment="PATH=/a \"b\"/50%%\\bin:/usr/bin""#;
        assert!(lines.contains(&var), "{unit}");
        assert!(!unit.contains("LANG"));
    }

    #[test]
    fn a_program_that_was_replaced_is_found_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let [hx, gone] = ["hx", "hx (deleted)"].map(|name| dir.path().join(name));
        assert_eq!(where_it_was(gone.clone()), hx);
        assert_eq!(where_it_was(hx.clone()), hx);
        fs::write(&gone, "").unwrap();
        assert_eq!(where_it_was(gone.clone()), gone);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_login_file_holds_any_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hx.plist");
        let read = |words: String| -> serde_json::Value {
            fs::write(&file, words).unwrap();
            let mut plutil = Command::new("/usr/bin/plutil");
            plutil.args(["-convert", "json", "-o", "-"]).arg(&file);
            serde_json::from_slice(&plutil.output().unwrap().stdout).unwrap()
        };
        let path = "/R&D <new>/bin:/usr/bin";
        let vars = |name: &str| (name == "PATH").then(|| path.to_string());
        let expected = serde_json::json!({
            "Label": "dev.swarmness.hx",
            "ProgramArguments": ["/R&D <new>/hx", "_login"],
            "RunAtLoad": true,
            "AbandonProcessGroup": true,
            "ProcessType": "Interactive",
            "EnvironmentVariables": {"PATH": path},
        });
        assert_eq!(read(launch_agent("/R&D <new>/hx", vars)), expected);
    }

    #[test]
    fn what_broke_is_said_in_one_sentence() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("engine.log");
        let old = "an older fault\n";
        let said = |printed: &str, status: i32| {
            fs::write(&log, format!("{old}{printed}")).unwrap();
            what_broke(ExitStatus::from_raw(status), &log, old.len() as u64)
        };
        let ended = |code: i32| code << 8;
        let panic = "thread 'main' panicked at x.rs:1:1:\nno room.\nnote: run with more\n\n";
        let tried = format!("It is written in {}. I try again.", log.display());
        let broke = |what: &str| format!("Something broke: {what}. {tried}");
        assert_eq!(said(panic, ended(101)), broke("no room"));
        assert_eq!(said("", ended(1)), broke("exit status: 1"));
        assert_eq!(said("", 9), broke("signal: 9 (SIGKILL)"));
    }
}
