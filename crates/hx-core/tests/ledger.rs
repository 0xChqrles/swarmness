//! The ledger: the file of events is the truth, nothing in it is guessed or lost, and the view is
//! made from it.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

use hx_core::keeper::{messages, talk, Course, TurnTo};
use hx_core::{
    close_charter, is_open, load_charter, record_charter, reopen_charter, sha256_hex,
    start_charter, CharterState, HxCoreError, Ledger,
};
use serde_json::{json, Value};
use tempfile::TempDir;

fn say(ledger: &mut Ledger, id: &str) {
    let said = json!({"id": id, "who": "owner", "text": id});
    ledger.append("message.said", "owner", said).unwrap();
}

/// A goal with one message.
fn goal() -> (TempDir, Ledger) {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    record_charter(&mut ledger, "g1", "A page that\n\"loads\" fast").unwrap();
    let active = json!({"id": "g1", "state": "active"});
    ledger.append("charter.changed", "owner", active).unwrap();
    say(&mut ledger, "n1");
    (dir, ledger)
}

fn said(ledger: &Ledger) -> Vec<String> {
    let all = messages(ledger).unwrap();
    all.into_iter().map(|m| m.id).collect()
}

fn write_at_the_end(ledger: &Ledger, bytes: &[u8]) {
    let mut options = OpenOptions::new();
    let mut file = options.append(true).open(ledger.events_path()).unwrap();
    file.write_all(bytes).unwrap();
}

/// A whole line, as another version of hx could have written it.
fn line(seq: usize, kind: &str, data: Value) -> Vec<u8> {
    let event = json!({"v": 1, "seq": seq, "ts": "2026-12-01T00:00:00.000Z", "type": kind,
        "by": "bench", "data": data});
    format!("{event}\n").into_bytes()
}

#[test]
fn a_goal_is_kept_in_the_owners_words_and_ends_once() {
    let (dir, mut ledger) = goal();
    let words = "A page that\n\"loads\" fast".to_string();
    let goal = load_charter(&ledger, "g1").unwrap();
    assert_eq!(goal, (CharterState::Active, words.clone()));
    assert!(is_open(&ledger, "g1").unwrap() && !is_open(&ledger, "g2").unwrap());

    let by_hx = json!({"id": "g1", "state": "ended"});
    assert!(ledger.append("charter.changed", "runner", by_hx).is_err());
    close_charter(&mut ledger, "g1", CharterState::Ended).unwrap();
    assert!(close_charter(&mut ledger, "g1", CharterState::Ended).is_err());
    assert!(!is_open(&ledger, "g1").unwrap());

    drop(ledger);
    let ledger = Ledger::open(dir.path()).unwrap();
    let goal = load_charter(&ledger, "g1").unwrap();
    assert_eq!(goal, (CharterState::Ended, words));
    assert!(ledger.verify().unwrap());
}

/// What was said before the start stays, whatever the owner takes back since.
#[test]
fn a_draft_is_started_with_other_words_or_ended() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    record_charter(&mut ledger, "g1", "A page").unwrap();
    say(&mut ledger, "n1");
    let now = talk(&ledger).unwrap();
    assert!(now.is_draft && now.started_at.is_none() && is_open(&ledger, "g1").unwrap());
    assert_eq!(now.goal, "n1", "how the talk began");

    start_charter(&mut ledger, "g1", Some("A fast\u{7} page")).unwrap();
    say(&mut ledger, "n2");
    let back = json!({"id": "n3", "who": "owner", "text": "A red page", "instead_of": "g1"});
    ledger.append("message.said", "owner", back).unwrap();
    let is_right = |ledger: &Ledger| {
        let now = talk(ledger).unwrap();
        assert!(!now.is_draft && now.started_at > Some(now.messages[0].at));
        assert_eq!(
            (now.goal.as_str(), said(ledger)),
            ("A red page", vec!["n1".to_string()])
        );
        let words = load_charter(ledger, "g1").unwrap();
        assert_eq!(words, (CharterState::Active, "A fast page".to_string()));
    };
    is_right(&ledger);
    ledger.rebuild().unwrap();
    is_right(&ledger);

    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    record_charter(&mut ledger, "g1", "A page").unwrap();
    close_charter(&mut ledger, "g1", CharterState::Ended).unwrap();
    assert!(!is_open(&ledger, "g1").unwrap());
    assert!(start_charter(&mut ledger, "g1", None).is_err());
}

/// Each `/goal` and each `/start` stays known, with the goal that was in force until then.
#[test]
fn a_goal_can_be_opened_again_and_again() {
    let (_dir, mut ledger) = goal();
    let back = json!({"id": "n2", "who": "owner", "text": "A red page", "instead_of": "g1"});
    ledger.append("message.said", "owner", back).unwrap();
    let was = talk(&ledger).unwrap();
    assert!(was.turns.is_empty() && was.goal_at.is_some());
    reopen_charter(&mut ledger, "g1", &was.goal).unwrap();
    assert!(reopen_charter(&mut ledger, "g1", "x").is_err());
    let by_hx = json!({"id": "g1", "state": "draft"});
    assert!(ledger.append("charter.changed", "runner", by_hx).is_err());
    let now = talk(&ledger).unwrap();
    assert!(now.is_draft && is_open(&ledger, "g1").unwrap());
    assert_eq!((now.goal.as_str(), now.goal_at), ("A red page", None));
    assert_eq!((now.started_at, now.since), (None, now.turns[0].at));
    say(&mut ledger, "n3");
    assert_eq!(talk(&ledger).unwrap().goal, "A red page");

    start_charter(&mut ledger, "g1", Some("A blue page")).unwrap();
    say(&mut ledger, "n4");
    let back = json!({"id": "n5", "who": "owner", "text": "A page", "instead_of": "g1"});
    ledger.append("message.said", "owner", back).unwrap();
    reopen_charter(&mut ledger, "g1", "A page").unwrap();
    start_charter(&mut ledger, "g1", Some("A page")).unwrap();
    let is_right = |ledger: &Ledger| {
        let now = talk(ledger).unwrap();
        assert_eq!((now.goal.as_str(), now.goal_at), ("A page", None));
        // What the owner took back in each round is still gone.
        assert_eq!(said(ledger), ["n3"]);
        let turns = now.turns.iter().map(|turn| match &turn.to {
            TurnTo::Work => "/start",
            TurnTo::Talk { goal, .. } => goal.as_str(),
        });
        let turns: Vec<_> = turns.collect();
        assert_eq!(turns, ["A red page", "/start", "A page", "/start"]);
        assert_eq!(now.started_at, Some(now.turns[3].at));
        assert_eq!(now.since, now.turns[3].at);
        assert!(ledger.verify().unwrap());
        now
    };
    let now = is_right(&ledger);
    ledger.rebuild().unwrap();
    assert_eq!(is_right(&ledger), now);
    close_charter(&mut ledger, "g1", CharterState::Ended).unwrap();
    assert!(reopen_charter(&mut ledger, "g1", "x").is_err());
}

/// A view from before 2026-12-30 does not know when the goal was started.
#[test]
fn a_goal_from_before_can_be_opened_again() {
    let (_dir, mut ledger) = goal();
    let ask = "DELETE FROM state WHERE key = 'start'";
    ledger.connection().execute(ask, []).unwrap();
    let was = Course::of(&ledger).unwrap();
    let start = chrono::DateTime::UNIX_EPOCH;
    assert!(was.is_work(start) && !was.has_begun() && was.since() == start);
    reopen_charter(&mut ledger, "g1", "A page").unwrap();
    start_charter(&mut ledger, "g1", Some("A red page")).unwrap();
    let now = talk(&ledger).unwrap();
    assert_eq!((now.turns.len(), said(&ledger).len()), (2, 1));
    let course = Course::of(&ledger).unwrap();
    assert!(course.is_work(now.messages[0].at) && !course.is_work(now.turns[0].at));
    assert_eq!(course.first_start(), start);
}

#[test]
fn a_last_line_that_was_cut_off_is_set_aside_and_said() {
    let (dir, ledger) = goal();
    let before = fs::read(ledger.events_path()).unwrap();
    let half = br#"{"v":1,"seq":4,"ty"#;
    write_at_the_end(&ledger, half);
    assert!(!ledger.verify().unwrap());
    drop(ledger);

    let mut ledger = Ledger::open(dir.path()).unwrap();
    let repair = ledger.last_repair().unwrap().clone();
    assert_eq!(fs::read(&repair.archive_path).unwrap(), half);
    assert_eq!(ledger.read_blob(&repair.fragment_blob).unwrap(), half);
    assert!(fs::read(ledger.events_path()).unwrap().starts_with(&before));
    assert_eq!(
        ledger.all_events().unwrap()[3].event_type,
        "ledger.repaired"
    );

    say(&mut ledger, "n2");
    assert_eq!(said(&ledger), ["n1", "n2"]);
    assert!(ledger.verify().unwrap());
}

/// Makes a damaged file from the lines of a whole one.
type Damage = fn(&[&str]) -> String;

#[test]
fn damage_before_the_end_is_never_repaired() {
    let damage: [(&str, Damage); 3] = [
        ("no event", |l| format!("{}\nrubbish\n{}\n", l[0], l[2])),
        ("one is missing", |l| format!("{}\n{}\n", l[0], l[2])),
        ("one is there twice", |l| {
            format!("{0}\n{0}\n{1}\n", l[0], l[1])
        }),
    ];
    for (what, damaged) in damage {
        let (dir, ledger) = goal();
        let path = ledger.events_path().to_path_buf();
        drop(ledger);
        let all = fs::read_to_string(&path).unwrap();
        let damaged = damaged(&all.lines().collect::<Vec<_>>());
        fs::write(&path, &damaged).unwrap();
        let opened = Ledger::open(dir.path());
        assert!(
            matches!(opened, Err(HxCoreError::Corruption { .. })),
            "{what}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), damaged, "{what}");
    }
}

#[test]
fn a_view_that_is_behind_gone_or_broken_is_made_again() {
    let (dir, ledger) = goal();
    // Written, and then the power was cut before the view had it.
    let last = json!({"id": "n2", "who": "owner", "text": "n2"});
    write_at_the_end(&ledger, &line(4, "message.said", last));
    let view = ledger.view_path().to_path_buf();
    drop(ledger);
    let is_whole = || {
        let ledger = Ledger::open(dir.path()).unwrap();
        assert_eq!(said(&ledger), ["n1", "n2"]);
        assert!(ledger.verify().unwrap());
        ledger
    };
    is_whole();
    fs::remove_file(&view).unwrap();
    is_whole();
    fs::write(&view, "this is no database").unwrap();
    let ledger = is_whole();
    // Another version of the view.
    let old = "UPDATE meta SET value = '3' WHERE key = 'schema'";
    ledger.connection().execute(old, []).unwrap();
    assert!(!ledger.verify().unwrap());
    drop(ledger);
    is_whole();
}

#[test]
fn events_of_the_first_version_stay_and_hold_up_nothing() {
    let (dir, ledger) = goal();
    let old = line(4, "pack.loaded", json!({"judge_kind": "none"}));
    write_at_the_end(&ledger, &old);
    drop(ledger);

    let mut ledger = Ledger::open(dir.path()).unwrap();
    say(&mut ledger, "n2");
    assert_eq!(said(&ledger), ["n1", "n2"]);
    assert!(ledger.verify().unwrap());
    let all = ledger.all_events().unwrap();
    assert_eq!(all[3].event_type, "pack.loaded");
    // They are not written any more.
    let new = ledger.append("pack.loaded", "supervisor", json!({}));
    assert!(new.is_err());
    assert_eq!(ledger.all_events().unwrap().len(), all.len());
}

#[test]
fn an_event_that_the_view_cannot_take_is_not_written() {
    let (_dir, mut ledger) = goal();
    let before = fs::read(ledger.events_path()).unwrap();
    for (kind, by, data) in [
        ("message.said", "owner", json!("no object")),
        (
            "message.said",
            "owner",
            json!({"who": "owner", "text": "no id"}),
        ),
        (
            "message.said",
            "somebody",
            json!({"id": "n2", "who": "owner", "text": "x"}),
        ),
        ("control.changed", "owner", json!({"active": true})),
        (
            "charter.changed",
            "owner",
            json!({"id": "g2", "state": "ended"}),
        ),
        // The goal is there already.
        (
            "charter.recorded",
            "owner",
            json!({"id": "g1", "state": "draft", "charter": "x"}),
        ),
    ] {
        assert!(
            ledger.append(kind, by, data.clone()).is_err(),
            "{kind} {data}"
        );
    }
    assert_eq!(fs::read(ledger.events_path()).unwrap(), before);
    assert!(ledger.verify().unwrap());
}

#[test]
fn a_blob_is_read_only_and_one_that_was_changed_is_noticed() {
    let (_dir, ledger) = goal();
    let hash = ledger.store_blob(b"something").unwrap();
    assert_eq!(hash, sha256_hex(b"something"));
    assert_eq!(ledger.store_blob(b"something").unwrap(), hash);

    let charter = ledger.all_events().unwrap()[0].data["charter"].clone();
    let charter = charter.as_str().unwrap();
    let file = ledger.blobs_dir().join(&charter[..2]).join(charter);
    let mut rights = fs::metadata(&file).unwrap().permissions();
    assert_eq!(rights.mode() & 0o777, 0o444);
    rights.set_mode(0o644);
    fs::set_permissions(&file, rights).unwrap();
    fs::write(&file, "[goal]\nstatement = \"Another\"\n").unwrap();
    assert!(load_charter(&ledger, "g1").is_err());
    assert!(!ledger.verify().unwrap());
}

#[test]
fn whoever_only_reads_changes_nothing() {
    let (dir, ledger) = goal();
    drop(ledger);
    let mut ledger = Ledger::open_read_only(dir.path()).unwrap();
    assert_eq!(said(&ledger), ["n1"]);
    let words = json!({"id": "n2", "who": "owner", "text": "x"});
    assert!(ledger.append("message.said", "owner", words).is_err());
    assert!(ledger.store_blob(b"x").is_err() && ledger.rebuild().is_err());
    assert!(Ledger::open_read_only(&dir.path().join("nowhere")).is_err());
}
