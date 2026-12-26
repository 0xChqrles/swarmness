//! `hx` with no argument opens the window. Three hidden words run the processes behind it
//! (`docs/spec/01-architecture.md` §4.5): `_goal` is the parent, which stays when the window
//! closes and starts `_engine` again when that breaks. `_engine` is the supervisor of one goal.
//! `_login` starts the parents when the owner logs in, so that a restart of the Mac ends no goal.

use std::env;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use hx_adapters::accounts::RealTools;
use hx_adapters::clock::SystemClock;
use hx_adapters::env::is_forbidden_api_key_var;
use hx_bench::alerts::FileAlertSink;
use hx_bench::common::{atomic_write_bytes, plain, BenchError, Result};
use hx_bench::goal::{check_place, find_goal};
use hx_bench::host_faults::{DiskSpaceProbe, SystemDiskSpaceProbe, SystemHostClock};
use hx_bench::keeper_loop::{run_goal, KeeperConfig, DISK_LEFT};
use hx_bench::supervisor::{Supervisor, SupervisorConfig};
use hx_bench::versions::project_of;
use hx_core::keeper::GoalFile;
use hx_tui::alpha::{run_window, Window};
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::supervisor_cmd::NoNetworkNeeded;

/// How the engine ends when another one has the goal.
const TAKEN: i32 = 3;
const AGAIN_AFTER: Duration = Duration::from_secs(10);
/// An engine that has run this long is well: what went wrong before is no trouble any more.
const IS_WELL: Duration = Duration::from_secs(60);

/// The exit code when there is no argument or one of the hidden words. `None`: another command.
pub fn early(args: &[OsString]) -> Option<i32> {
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
    if !cfg!(target_os = "macos") {
        return Err("This first version of hx only runs on a Mac.".to_string());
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
        start_with_the_mac();
    }
    run_window(Window {
        root,
        project,
        ensure_running: Box::new(|home| {
            // Also for a goal that began after the window had opened.
            start_with_the_mac();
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
    Ok(fs::canonicalize(env::current_exe()?)?.with_file_name(name))
}

fn start_parent(home: &Path) -> io::Result<()> {
    let log = open_log(home)?;
    let mut parent = Command::new(env::current_exe()?)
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

/// Has the Mac start `hx _login` from the next login on. What cannot be written stops nothing.
fn start_with_the_mac() {
    let home = env::var_os("HOME").filter(|_| env::var_os("HX_ROOT").is_none());
    let (Some(home), Ok(hx)) = (home, env::current_exe()) else {
        return;
    };
    let file = Path::new(&home).join("Library/LaunchAgents/dev.swarmness.hx.plist");
    let words = login_file(&hx.to_string_lossy(), |name| env::var(name).ok());
    if fs::read(&file).ok().as_deref() != Some(words.as_bytes()) {
        let _ = atomic_write_bytes(&file, words.as_bytes());
    }
}

/// At login there is no PATH of a shell, and the tools are found by it. Without
/// `AbandonProcessGroup` launchd would end what `_login` has started, and without a `ProcessType` it
/// would slow all of it down, also an instrument that measures a time.
fn login_file(hx: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let escaped = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;");
    let hx = escaped(hx);
    let vars = ["PATH", "LANG"].into_iter().filter_map(|name| {
        let value = escaped(&var(name)?);
        Some(format!("<key>{name}</key><string>{value}</string>\n"))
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
        let mut engine = Command::new(env::current_exe()?)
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
    let mut supervisor = start(home, &work)?.with_keeper(KeeperConfig {
        work,
        project: goal_file(home)?.project,
        tools: Arc::new(RealTools {
            root: root.to_path_buf(),
        }),
        ask_program: beside("hx-ask-goal")?,
    })?;
    run_goal(&mut supervisor, &stop)
}

fn goal_file(home: &Path) -> Result<GoalFile> {
    Ok(serde_json::from_slice(&fs::read(home.join("goal.json"))?)?)
}

fn start(home: &Path, work: &Path) -> Result<Supervisor<FileAlertSink>> {
    let (pack, versions) = (home.join("pack"), home.join("versions.git"));
    let mut config = SupervisorConfig::new(home, work, pack, versions, home.join("eval"));
    config.require_charter = true;
    let disk = SystemDiskSpaceProbe.usage(home)?;
    config.disk_watermark_config.high_watermark = 1.0 - DISK_LEFT as f64 / disk.total_bytes as f64;
    let mut tries = 0;
    loop {
        let started = Supervisor::start_multi(
            config.clone(),
            Vec::new(),
            Arc::new(SystemClock),
            Arc::new(SystemHostClock::new()),
            Arc::new(NoNetworkNeeded),
            Arc::new(SystemDiskSpaceProbe),
            FileAlertSink::new(home.join("log/alerts.jsonl")),
        );
        tries += 1;
        match started {
            // A window that looks or writes holds the lock for a moment.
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
        assert_eq!(read(login_file("/R&D <new>/hx", vars)), expected);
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
