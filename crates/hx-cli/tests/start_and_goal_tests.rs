//! `hx ask --goal`, `hx supervisor` and the service units that start it
//! (`09-owner-controls.md` §3, `01-architecture.md` §8, `11-goals-and-judges.md` §3).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::{close_charter, record_charter, CharterState, Ledger};
use serde_json::Value;
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."

[done]
text = "The toy score is 10 or more."

[budget]
quota_share = { claude = 0.5 }
owner_minutes_per_week = 30
money = 0
"#;

fn hx(cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hx"));
    cmd.args(args).current_dir(cwd).stdin(Stdio::null());
    for var in ["HX_HOME", "HX_PACK", "HX_REPO", "HX_WORK", "HX_EVAL"] {
        cmd.env_remove(var);
    }
    cmd
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    hx(cwd, args).output().expect("start hx")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn events(home: &Path) -> Vec<Value> {
    fs::read_to_string(home.join("ledger/events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let from = entry.unwrap().path();
        let to = dst.join(from.file_name().unwrap());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn toy_pack() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy")
}

/// A home that holds its pack and its repository, as the supervisor looks for them.
fn furnished_home(root: &Path) -> (PathBuf, String) {
    let home = root.join("home");
    let tree = root.join("tree");
    copy_dir(&toy_pack(), &home.join("pack"));
    fs::create_dir_all(tree.join("solver")).unwrap();
    fs::write(
        tree.join("solver/toy.toml"),
        "base = 100.0\nrun_sd = 0.02\narm_sd = 0.005\nlineage = \"main\"\nwrong_all = false\n",
    )
    .unwrap();
    let commit = seed_bare_repo_from_tree(&home.join("source.git"), &tree, "first base").unwrap();
    (home, commit)
}

/// Kills a supervisor that a failed test leaves behind.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(90), "no {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn ask_attaches_the_question_to_the_goal() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let ask = |more: &[&str]| {
        let mut args = vec!["--home", home.to_str().unwrap(), "ask", "--kind", "build"];
        args.extend(more);
        run(tmp.path(), &args)
    };
    let questions = || of_type(&events(&home), "question.created").len();

    // No goal in the ledger: as before goals existed.
    let out = ask(&["Try", "the", "first", "thing"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(said(&out).contains("created question q1"), "{}", said(&out));
    let out = ask(&["--goal", "g9", "Try it"]);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).contains("goal g9 does not exist"));

    // One open goal: it is used and named.
    let mut ledger = Ledger::open(&home).unwrap();
    record_charter(&mut ledger, "g1", CHARTER, "owner").unwrap();
    drop(ledger);
    let out = ask(&["--pool", "loops", "Try the second thing"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(
        said(&out).contains("question q2 filed for goal g1"),
        "{}",
        said(&out)
    );
    let log = events(&home);
    let filed = of_type(&log, "question.created");
    assert_eq!(filed[0]["data"].get("goal"), None);
    assert_eq!(filed[1]["data"]["goal"], "g1");

    // Two open goals: the owner has to say which one.
    let mut ledger = Ledger::open(&home).unwrap();
    record_charter(&mut ledger, "g3", CHARTER, "owner").unwrap();
    drop(ledger);
    let out = ask(&["Try the third thing"]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(
        said(&out).contains("several goals are open (g1, g3); add --goal"),
        "{}",
        said(&out)
    );
    assert_eq!(questions(), 2);

    // The same pool for another goal is another question.
    let out = ask(&["--goal", "g3", "--pool", "loops", "Try the third thing"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let out = ask(&["--goal", "g3", "--pool", "loops", "Try it again"]);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).contains("duplicate"), "{}", said(&out));
    assert_eq!(questions(), 3);

    // A closed goal takes no question, and an unknown one neither.
    let mut ledger = Ledger::open(&home).unwrap();
    close_charter(
        &mut ledger,
        "g1",
        CharterState::Stopped,
        None,
        None,
        "owner",
    )
    .unwrap();
    drop(ledger);
    for (goal, words) in [
        ("g1", "goal g1 is stopped; it takes no more questions"),
        ("g9", "goal g9 does not exist"),
    ] {
        let out = ask(&["--goal", goal, "Try the fourth thing"]);
        assert_eq!(out.status.code(), Some(1), "{}", said(&out));
        assert!(said(&out).contains(words), "{}", said(&out));
    }
    assert_eq!(questions(), 3);
}

#[test]
fn supervisor_needs_its_settings() {
    // A folder in which every other command would find the toy pack and a repository.
    let tmp = TempDir::new().unwrap();
    copy_dir(&toy_pack(), &tmp.path().join("packs/toy"));
    seed_bare_repo_from_tree(&tmp.path().join(".git"), &toy_pack(), "x").unwrap();
    let home = tmp.path().join("home");
    let h = home.to_str().unwrap();

    let pack = tmp.path().join("packs/toy");
    let repo = tmp.path().join(".git");
    let (p, r) = (pack.to_str().unwrap(), repo.to_str().unwrap());
    for (args, names) in [
        (vec!["--home", h, "supervisor"], ["--pack", "HX_PACK"]),
        (
            vec!["--home", h, "--pack", p, "supervisor", "--work", "w"],
            ["--repo", "HX_REPO"],
        ),
        (
            vec!["--home", h, "--pack", p, "--repo", r, "supervisor"],
            ["--work", "HX_WORK"],
        ),
    ] {
        let out = run(tmp.path(), &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", said(&out));
        for name in names {
            assert!(said(&out).contains(name), "{args:?}: {}", said(&out));
        }
        assert!(!home.exists(), "{args:?} left a ledger behind");
    }

    // A folder that is no repository would refuse every build.
    let args = [
        "--home",
        h,
        "--pack",
        p,
        "--repo",
        p,
        "supervisor",
        "--work",
        "w",
    ];
    let alone = TempDir::new().unwrap();
    let plain = alone.path().to_str().unwrap();
    let args = args.map(|a| if a == p { plain } else { a });
    let out = run(tmp.path(), &args);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).contains("is not a git repository"));

    // A pack that is named and cannot be loaded is a failure, not a missing setting.
    let bad = tmp.path().join("bad");
    fs::create_dir_all(&bad).unwrap();
    fs::write(bad.join("pack.toml"), "not a pack").unwrap();
    let b = bad.to_str().unwrap();
    let args = [
        "--home",
        h,
        "--pack",
        b,
        "--repo",
        r,
        "supervisor",
        "--work",
        "w",
    ];
    let out = run(tmp.path(), &args);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
}

#[test]
fn supervisor_starts_and_stops_on_a_signal() {
    let tmp = TempDir::new().unwrap();
    let (home, commit) = furnished_home(tmp.path());
    let work = tmp.path().join("work");
    let (h, w) = (home.to_str().unwrap(), work.to_str().unwrap());

    // A measure waits in the queue before the supervisor starts.
    let repo = home.join("source.git");
    let args = [
        "--home",
        h,
        "--repo",
        repo.to_str().unwrap(),
        "measure",
        &commit,
        "--base",
        &commit,
    ];
    let out = run(tmp.path(), &args);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));

    let log = tmp.path().join("said.txt");
    let mut sup = Running(
        hx(tmp.path(), &["--home", h, "supervisor", "--work", w])
            .stdout(fs::File::create(&log).unwrap())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    wait_until("verdict on the queued measure", || {
        assert!(sup.0.try_wait().unwrap().is_none(), "it ended by itself");
        !of_type(&events(&home), "verdict.recorded").is_empty()
    });
    assert!(fs::read_to_string(&log).unwrap().contains(
        "no vendor is registered, so no leg starts: legs cannot run as the worker user yet; \
         questions, pauses and measures already queued go on"
    ));

    // A second one does not start. The first one takes the owner's commands, with the goal.
    let second = run(tmp.path(), &["--home", h, "supervisor", "--work", w]);
    assert_eq!(second.status.code(), Some(3), "{}", said(&second));
    assert!(said(&second).contains("another hx command or supervisor holds this home"));
    let lease = run(tmp.path(), &["--home", h, "lease", "1h"]);
    assert_eq!(lease.status.code(), Some(0), "{}", said(&lease));
    let asked = run(
        tmp.path(),
        &["--home", h, "ask", "--kind", "build", "Try", "it"],
    );
    assert_eq!(asked.status.code(), Some(0), "{}", said(&asked));

    let pid = sup.0.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let end = sup.0.wait().unwrap();
    assert_eq!(end.code(), Some(0));
    let all = events(&home);
    let stopped = of_type(&all, "supervisor.stopped");
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["data"]["reason"], "signal");
    assert!(!home.join("STOP").exists());
    assert!(of_type(&all, "leg.started").is_empty());
}

#[test]
fn service_units_match_the_command() {
    let tmp = TempDir::new().unwrap();
    for unit in ["--systemd", "--launchd"] {
        let print = |more: &[&str], work: Option<&str>| {
            let mut args = vec!["--home", "/srv/hx", "service", "print", unit];
            args.extend(more);
            let mut cmd = hx(tmp.path(), &args);
            if let Some(w) = work {
                cmd.env("HX_WORK", w);
            }
            let out = cmd.output().unwrap();
            assert_eq!(out.status.code(), Some(0), "{}", said(&out));
            String::from_utf8(out.stdout).unwrap()
        };
        let work_of = |text: &str| {
            let after = text.split_once("HX_WORK").expect("HX_WORK in the unit").1;
            let start = after.find('/').unwrap();
            // The plist writes `</key>` first.
            let after = after[start..].trim_start_matches("/key>");
            let start = after.find("/").unwrap();
            after[start..]
                .split(['\n', '<'])
                .next()
                .unwrap()
                .to_string()
        };
        assert_eq!(work_of(&print(&[], None)), "/srv/hx/work");
        assert_eq!(work_of(&print(&[], Some("/srv/w1"))), "/srv/w1");
        let named = print(&["--work-dir", "/srv/w2"], Some("/srv/w1"));
        assert_eq!(work_of(&named), "/srv/w2");
        assert!(!named.contains("/logs/"), "{named}");
    }
    let unit = run(
        tmp.path(),
        &["--home", "/srv/hx", "service", "print", "--systemd"],
    );
    assert!(said(&unit).contains("RestartPreventExitStatus=2 3\n"));
}
