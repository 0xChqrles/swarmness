//! What the owner's window asks of an engine, and how both share the folder of a goal.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hx_adapters::SystemClock;
use hx_bench::common::BenchError;
use hx_bench::control::{send_owner_command, OwnerCommand, OwnerDecision};
use hx_bench::engine::{Engine, RealDisk};
use hx_bench::goal::start_goal;
use hx_bench::records::{is_engine_running, open_verified_ledger};
use hx_core::keeper::{is_draft, messages, GOAL};
use hx_core::{is_open, Ledger};
use serde_json::{json, Value};
use tempfile::TempDir;

const LONG: Duration = Duration::from_secs(30);

/// A goal that nobody works on.
fn goal() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let [root, project] = ["root", "project"].map(|name| dir.path().join(name));
    fs::create_dir(&root).unwrap();
    fs::create_dir(&project).unwrap();
    let home = start_goal(&root, &project, "Export as CSV").unwrap();
    (dir, home)
}

fn engine(home: &Path) -> Result<Engine, BenchError> {
    Engine::start(home, Arc::new(SystemClock), Arc::new(RealDisk))
}

fn say(text: &str) -> OwnerCommand {
    let decision = OwnerDecision::Say {
        text: text.to_string(),
        instead_of: None,
    };
    OwnerCommand::Decide { decision }
}

fn said(home: &Path) -> Vec<String> {
    let all = messages(&open_verified_ledger(home).unwrap().ledger).unwrap();
    all.into_iter().map(|m| m.text).collect()
}

fn ask(home: &Path, id: &str, request: &str) {
    fs::write(home.join(format!("control/outbox/{id}.json")), request).unwrap();
}

fn answer(home: &Path, id: &str) -> Value {
    let raw = fs::read(home.join(format!("control/inbox/{id}.json"))).unwrap();
    serde_json::from_slice(&raw).unwrap()
}

fn outbox(home: &Path) -> usize {
    fs::read_dir(home.join("control/outbox")).unwrap().count()
}

#[test]
fn a_goal_has_one_engine_at_a_time() {
    let (_dir, home) = goal();
    assert!(!is_engine_running(&home));
    let first = engine(&home).unwrap();
    assert!(is_engine_running(&home));
    let second = engine(&home).map(|_| ());
    assert!(matches!(second, Err(BenchError::SupervisorAlreadyRunning)));
    drop(first);
    assert!(!is_engine_running(&home));
    engine(&home).unwrap();
}

#[test]
fn the_owner_is_heard_with_and_without_an_engine() {
    let (_dir, home) = goal();
    assert!(send_owner_command(&home, say("one"), LONG).unwrap().ok);

    let mut engine = engine(&home).unwrap();
    let is_done = AtomicBool::new(false);
    std::thread::scope(|both| {
        both.spawn(|| {
            let send = |command| send_owner_command(&home, command, LONG).unwrap();
            assert!(send(say("two")).ok);
            let refused = send(say("  "));
            assert!(!refused.ok && refused.message.contains("nothing to say"));
            assert!(send(OwnerCommand::Stop).ok);
            assert!(home.join("STOP").exists());
            assert!(send(OwnerCommand::Resume).ok);
            assert!(!home.join("STOP").exists());
            let decision = OwnerDecision::End;
            assert!(send(OwnerCommand::Decide { decision }).ok);
            is_done.store(true, Ordering::SeqCst);
        });
        while !is_done.load(Ordering::SeqCst) {
            engine.tick().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    assert_eq!(said(&home), ["one", "two"]);
    assert!(!is_open(engine.ledger(), GOAL).unwrap());
    assert!(engine.ledger().verify().unwrap());
    assert_eq!(outbox(&home), 0);
}

#[test]
fn an_engine_that_does_not_answer_gets_the_request_taken_back() {
    let (_dir, home) = goal();
    let mut engine = engine(&home).unwrap();
    let sent = send_owner_command(&home, say("one"), Duration::from_millis(50));
    assert!(matches!(sent, Err(BenchError::SupervisorSilent(_))));
    assert_eq!(outbox(&home), 0);
    // But a stop holds, whoever hears it and when.
    let sent = send_owner_command(&home, OwnerCommand::Stop, Duration::from_millis(50));
    assert!(matches!(sent, Err(BenchError::SupervisorSilent(_))));
    engine.tick().unwrap();
    assert!(said(&home).is_empty() && home.join("STOP").exists());
    assert_eq!(outbox(&home), 0);
}

#[test]
fn old_unreadable_and_late_requests_are_answered() {
    let (_dir, home) = goal();
    let mut first = engine(&home).unwrap();
    fs::write(home.join("STOP"), "stop\n").unwrap();
    let request = |id: &str, command: Value, more: Value| {
        let mut all = json!({"v": 1, "id": id, "command": command});
        all.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        all.to_string()
    };
    let say = |text: &str| json!({"cmd": "decide", "decision": {"decision": "say", "text": text}});
    // As a window from before 2026-12-27 writes it.
    let resume = json!({"cmd": "resume", "provider": null});
    ask(&home, "a", &request("a", resume, json!({})));
    let past = json!({"expires_at": "2026-01-01T00:00:00Z"});
    ask(&home, "b", &request("b", say("too late"), past));
    ask(&home, "c", "rubbish");
    let unknown = json!({"cmd": "publish"});
    ask(&home, "d", &request("d", unknown, json!({})));
    first.tick().unwrap();
    let is_ok = ["a", "b", "c", "d"].map(|id| answer(&home, id)["ok"].as_bool().unwrap());
    assert_eq!(is_ok, [true, false, false, false]);
    assert!(!home.join("STOP").exists());
    drop(first);

    // This one was taken up, and then the engine was gone.
    ask(&home, "e", &request("e", say("perhaps"), json!({})));
    let outbox_of = |name: &str| home.join("control/outbox").join(name);
    fs::rename(outbox_of("e.json"), outbox_of("e.taken")).unwrap();
    engine(&home).unwrap().tick().unwrap();
    let words = answer(&home, "e");
    assert!(words["message"].as_str().unwrap().contains("not known"));
    assert_eq!(outbox(&home), 0);
    assert!(said(&home).is_empty());
}

#[test]
fn a_window_reads_a_goal_whose_view_is_of_another_version() {
    let (_dir, home) = goal();
    send_owner_command(&home, say("one"), LONG).unwrap();
    let ledger = Ledger::open(&home).unwrap();
    let old = "UPDATE meta SET value = '3' WHERE key = 'schema'";
    ledger.connection().execute(old, []).unwrap();
    let view = ledger.view_path().to_path_buf();
    drop(ledger);
    let before = fs::read(&view).unwrap();
    // The engine of that version runs, so its view stays as it is.
    let lock = fs::File::open(home.join("supervisor.lockfile")).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    assert!(is_engine_running(&home));
    assert_eq!(said(&home), ["one"]);
    assert_eq!(fs::read(&view).unwrap(), before);
}

/// An engine from before an update does not know every request: the window says what helps.
#[test]
fn an_older_engine_that_does_not_know_a_request_is_named() {
    let (_dir, home) = goal();
    let outbox = home.join("control/outbox");
    fs::create_dir_all(&outbox).unwrap();
    let lock = fs::File::create(home.join("supervisor.lockfile")).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let decision = OwnerDecision::Goal { text: None };
    let sent = std::thread::scope(|both| {
        let sent = both
            .spawn(|| send_owner_command(&home, OwnerCommand::Decide { decision }, LONG).unwrap());
        while !sent.is_finished() {
            for entry in fs::read_dir(&outbox).unwrap() {
                let request = entry.unwrap().path();
                if request.extension().is_some_and(|e| e == "json") {
                    let id = request.file_stem().unwrap().to_str().unwrap().to_string();
                    let words = "the request could not be read: nothing was recorded";
                    let answer = json!({"v": 1, "id": id, "ok": false, "message": words});
                    fs::create_dir_all(home.join("control/inbox")).unwrap();
                    fs::remove_file(&request).unwrap();
                    let inbox = home.join(format!("control/inbox/{id}.json"));
                    fs::write(inbox, answer.to_string()).unwrap();
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        sent.join().unwrap()
    });
    assert!(!sent.ok && sent.message.contains("from before the update"));
    assert!(!sent.message.contains("could not be read"));
    assert!(!is_draft(&open_verified_ledger(&home).unwrap().ledger).unwrap());
}
