//! 01 §4.2: what an owner is told when the holder of the lock is slow, silent or gone. The lock is
//! held by the test, which stands in for the supervisor.

use chrono::{TimeZone, Utc};
use hx_bench::common::BenchError;
use hx_bench::owner_decisions::OwnerDecision;
use hx_bench::supervisor::{
    send_owner_command, ControlRequest, ControlResponse, OwnerCommand, SupervisorLock,
};
use hx_core::Ledger;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tempfile::TempDir;

fn held_home() -> (TempDir, SupervisorLock) {
    let home = TempDir::new().unwrap();
    drop(Ledger::open(home.path()).unwrap());
    let lock = SupervisorLock::acquire(home.path()).unwrap();
    (home, lock)
}

fn outbox(home: &Path) -> Vec<PathBuf> {
    let Ok(dir) = fs::read_dir(home.join("control/outbox")) else {
        return Vec::new();
    };
    dir.map(|e| e.unwrap().path()).collect()
}

fn requests(home: &Path) -> Vec<PathBuf> {
    let mut files = outbox(home);
    files.retain(|p| {
        p.extension().is_some_and(|e| e == "json")
            && !p.file_name().unwrap().to_string_lossy().starts_with('.')
    });
    files
}

fn send(home: &Path, command: OwnerCommand, wait_ms: u64) -> Result<ControlResponse, BenchError> {
    // An owner's `now` far from the host's clock must not matter.
    let now = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).unwrap();
    send_owner_command(home, command, now, Duration::from_millis(wait_ms))
}

fn silence(result: Result<ControlResponse, BenchError>) -> String {
    match result {
        Err(BenchError::SupervisorSilent(text)) => {
            assert!(!text.contains("evaluator"), "{text}");
            text
        }
        other => panic!("expected silence, got {other:?}"),
    }
}

/// Takes the first request that appears, as the supervisor does.
fn take(home: &Path) -> (String, PathBuf) {
    loop {
        if let Some(path) = requests(home).pop() {
            let taken = path.with_extension("taken");
            if fs::rename(&path, &taken).is_ok() {
                let id = path.file_stem().unwrap().to_str().unwrap().to_string();
                return (id, taken);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn answer(home: &Path, id: &str, taken: &Path) {
    let inbox = home.join("control/inbox");
    fs::create_dir_all(&inbox).unwrap();
    let text = format!(r#"{{"v":1,"id":"{id}","ok":true,"message":"done"}}"#);
    fs::write(inbox.join(".aside"), text).unwrap();
    fs::rename(inbox.join(".aside"), inbox.join(format!("{id}.json"))).unwrap();
    fs::remove_file(taken).unwrap();
}

#[test]
fn every_command_but_stop_is_withdrawn_when_nobody_takes_it() {
    let (home, _lock) = held_home();
    let home = home.path();
    let log = fs::read(home.join("ledger/events.jsonl")).unwrap_or_default();
    let text = || "x".to_string();
    for command in [
        OwnerCommand::Lease {
            duration_secs: Some(60),
            off: false,
        },
        OwnerCommand::Pause { provider: None },
        OwnerCommand::Resume { provider: None },
        OwnerCommand::Drain,
        OwnerCommand::Ask {
            kind: "build".to_string(),
            statement: text(),
            pool: None,
            target: None,
            class: "private".to_string(),
            reopen_closure: None,
            goal: None,
        },
        OwnerCommand::Pin {
            question_id: text(),
            off: false,
        },
        OwnerCommand::Drop {
            question_id: text(),
            reason: text(),
        },
        OwnerCommand::Reopen {
            target_id: text(),
            reason: text(),
        },
        OwnerCommand::Class {
            record_id: text(),
            new_class: "open".to_string(),
            to_family: None,
            reason: None,
        },
        OwnerCommand::Decide {
            decision: OwnerDecision::FleetMaxLegs { max: 2 },
        },
    ] {
        let told = silence(send(home, command.clone(), 10));
        assert!(
            told.contains("withdrawn, nothing was recorded"),
            "{command:?}: {told}"
        );
        assert!(outbox(home).is_empty(), "{command:?} stayed behind");
    }
    assert_eq!(
        fs::read(home.join("ledger/events.jsonl")).unwrap_or_default(),
        log
    );
}

#[test]
fn stop_is_never_withdrawn_and_silence_does_not_hide_that_it_is_in_place() {
    let (home, _lock) = held_home();
    let home = home.path();
    let told = silence(send(home, OwnerCommand::Stop, 10));
    assert!(told.contains("STOP is in place"), "{told}");
    assert!(home.join("STOP").exists());
    let waiting = requests(home);
    assert_eq!(waiting.len(), 1);
    let request: ControlRequest = serde_json::from_slice(&fs::read(&waiting[0]).unwrap()).unwrap();
    assert!(matches!(request.command, OwnerCommand::Stop));
    assert_eq!(request.expires_at, None);
}

#[test]
fn a_request_taken_up_is_waited_for_and_never_called_withdrawn() {
    let (home, _lock) = held_home();
    let home = home.path();
    // Taken in time, answered well after the owner's own limit.
    std::thread::scope(|s| {
        s.spawn(|| {
            let (id, taken) = take(home);
            std::thread::sleep(Duration::from_millis(1_600));
            answer(home, &id, &taken);
        });
        assert!(send(home, OwnerCommand::Drain, 1_000).unwrap().ok);
    });
    assert!(outbox(home).is_empty());

    // Taken and never answered.
    std::thread::scope(|s| {
        let supervisor = s.spawn(|| take(home));
        let Err(BenchError::ResultUnknown(told)) = send(home, OwnerCommand::Drain, 1_000) else {
            panic!("the request may have been carried out");
        };
        assert!(
            told.contains("not known yet") && told.contains("look at the ledger"),
            "{told}"
        );
        assert!(!told.contains("withdrawn"), "{told}");
        assert!(supervisor.join().unwrap().1.exists());
    });
}

#[test]
fn a_request_is_either_withdrawn_or_taken_never_both() {
    const ROUNDS: usize = 200;
    let (home, _lock) = held_home();
    let home = home.path();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let supervisor = s.spawn(|| {
            let mut taken_up = 0;
            while !done.load(Ordering::Relaxed) {
                for path in requests(home) {
                    let taken = path.with_extension("taken");
                    if fs::rename(&path, &taken).is_ok() {
                        taken_up += 1;
                        answer(home, path.file_stem().unwrap().to_str().unwrap(), &taken);
                    }
                }
            }
            taken_up
        });
        let mut answered = 0;
        for _ in 0..ROUNDS {
            match send(home, OwnerCommand::Drain, 0) {
                Ok(_) => answered += 1,
                other => assert!(silence(other).contains("withdrawn")),
            }
        }
        done.store(true, Ordering::Relaxed);
        assert_eq!(supervisor.join().unwrap(), answered);
        println!("{answered} of {ROUNDS} taken up");
    });
    assert!(outbox(home).is_empty());
}
