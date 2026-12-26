//! 01 §4.2: reads go through one verified source, never write in the home, and stay quick on a
//! large ledger.

use chrono::{TimeZone, Utc};
use hx_bench::morning::{open_verified_ledger, read_status_view, read_status_view_from};
use hx_bench::supervisor::SupervisorLock;
use hx_core::{build_team_feed, load_fleet_config, set_fleet_config, Ledger};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

fn set_fleet(home: &Path, max: u32) {
    let mut ledger = Ledger::open(home).unwrap();
    let mut fleet = load_fleet_config(&ledger).unwrap();
    fleet.max_total_legs = max;
    set_fleet_config(&mut ledger, &fleet, "owner").unwrap();
}

/// A home whose last event says 9 legs, a view saved one event earlier, and one blob.
fn home() -> (TempDir, Vec<u8>, String) {
    let home = TempDir::new().unwrap();
    set_fleet(home.path(), 5);
    let earlier = fs::read(view(home.path())).unwrap();
    set_fleet(home.path(), 9);
    let blob = Ledger::open(home.path()).unwrap().store_blob(b"kept");
    (home, earlier, blob.unwrap())
}

fn view(home: &Path) -> PathBuf {
    home.join("ledger/view.sqlite")
}

type Tree = BTreeMap<PathBuf, (u32, SystemTime, Vec<u8>)>;

fn tree(dir: &Path) -> Tree {
    let mut all = Tree::new();
    let meta = fs::metadata(dir).unwrap();
    let seen = |bytes| (meta.permissions().mode(), meta.modified().unwrap(), bytes);
    if meta.is_dir() {
        all.insert(dir.to_path_buf(), seen(Vec::new()));
        for entry in fs::read_dir(dir).unwrap() {
            all.extend(tree(&entry.unwrap().path()));
        }
    } else {
        all.insert(dir.to_path_buf(), seen(fs::read(dir).unwrap()));
    }
    all
}

/// Reads everything through the verified ledger and says whether a scratch view was needed.
fn reads_nine_legs(home: &Path, blob: &str) -> bool {
    let before = tree(home);
    let verified = open_verified_ledger(home).unwrap();
    let ledger = &verified.ledger;
    let scratch = (ledger.home_dir() != home).then(|| ledger.home_dir().to_path_buf());
    assert!(ledger.is_read_only());
    assert_eq!(load_fleet_config(ledger).unwrap().max_total_legs, 9);
    assert_eq!(ledger.read_blob(blob).unwrap(), b"kept");
    let status = read_status_view_from(ledger, home, Utc::now()).unwrap();
    assert_eq!(status.fleet_max_legs, Some(9));
    assert_eq!(
        read_status_view(home, Utc::now()).unwrap().fleet_max_legs,
        Some(9)
    );
    build_team_feed(ledger, None, None).unwrap();
    drop(verified);
    if let Some(ref dir) = scratch {
        assert!(!dir.exists(), "the scratch view is removed");
    }
    assert_eq!(tree(home), before, "reading changed the home");
    scratch.is_some()
}

#[test]
fn a_view_that_matches_the_log_is_read_where_it_is() {
    let (home, _, blob) = home();
    assert!(!reads_nine_legs(home.path(), &blob));
}

#[test]
fn a_missing_an_old_and_a_lagging_view_are_rebuilt_aside() {
    let (home, earlier, blob) = home();
    let home = home.path();
    let good = fs::read(view(home)).unwrap();

    fs::remove_file(view(home)).unwrap();
    assert!(reads_nine_legs(home, &blob), "missing");

    fs::write(view(home), earlier).unwrap();
    assert!(reads_nine_legs(home, &blob), "lagging");

    fs::write(view(home), good).unwrap();
    let db = Connection::open(view(home)).unwrap();
    db.execute_batch("UPDATE meta SET value = '2' WHERE key = 'schema'; DROP TABLE claim;")
        .unwrap();
    drop(db);
    assert!(reads_nine_legs(home, &blob), "old schema");
}

#[test]
fn a_view_behind_a_writer_is_given_time_then_rebuilt_aside() {
    let (home, earlier, blob) = home();
    let home = home.path();
    let good = fs::read(view(home)).unwrap();
    let _lock = SupervisorLock::acquire(home).unwrap();

    fs::write(view(home), &earlier).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(80));
            fs::write(home.join("aside"), &good).unwrap();
            fs::rename(home.join("aside"), view(home)).unwrap();
        });
        let verified = open_verified_ledger(home).unwrap();
        assert_eq!(verified.ledger.home_dir(), home, "no scratch was needed");
        assert_eq!(
            load_fleet_config(&verified.ledger).unwrap().max_total_legs,
            9
        );
    });

    fs::write(view(home), &earlier).unwrap();
    assert!(reads_nine_legs(home, &blob));
}

#[test]
fn a_line_half_written_is_no_event_and_an_unreadable_log_is_an_error() {
    let (home, _, blob) = home();
    let home = home.path();
    let log = home.join("ledger/events.jsonl");
    let mut torn = fs::read(&log).unwrap();
    torn.extend_from_slice(b"{\"v\":1,\"seq\":3,");
    fs::write(&log, torn).unwrap();
    assert!(reads_nine_legs(home, &blob));
    let events = open_verified_ledger(home).unwrap().ledger.all_events();
    assert_eq!(events.unwrap().len(), 2, "no repair is invented");

    fs::remove_file(&log).unwrap();
    let error = open_verified_ledger(home).err().unwrap().to_string();
    assert!(error.contains("events.jsonl"), "{error}");
}

/// Fills the view directly: thousands of appends would only measure the disk.
fn large_ledger(home: &Path, legs: usize) {
    let ledger = Ledger::open(home).unwrap();
    let result = ledger
        .store_blob(br#"{"summary":"tried","answer":"no","cards":[],"surprises":["odd"]}"#)
        .unwrap();
    drop(ledger);
    let mut db = Connection::open(view(home)).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute_batch(
        "INSERT INTO artifact (hash, commit_hash, use, toolchain, flags, built_at) \
         VALUES ('a', 'c', 'measure', 't', 'f', '2026-01-01T00:00:00Z'); \
         INSERT INTO base (id, commit_hash, artifact, origin, lineage, class, since) \
         VALUES ('b1', 'c', 'a', 'ours', 'main', 'private', '2026-01-01T00:00:00Z');",
    )
    .unwrap();
    for i in 0..legs {
        let at = Utc.timestamp_opt(1_770_000_000 + i as i64, 0).unwrap();
        let at = at.to_rfc3339();
        let (q, l, s) = (format!("q{i}"), format!("l{i}"), format!("s{i}"));
        tx.execute(
            "INSERT INTO question (id, kind, statement, pool, price, class, card_allowance, \
             state, origin, created_at, changed_at) \
             VALUES (?1, ?2, 'try', ?3, ?4, 'private', 1, ?5, 'owner', ?6, ?6)",
            params![
                q,
                if i % 50 == 0 { "break" } else { "build" },
                (i % 5 != 0).then(|| format!("pool{}", i % 97)),
                (i % 3 == 0).then(|| format!("p{}", i * 7 % legs)),
                ["open", "closed", "active", "blocked"][i % 4],
                at
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO leg (id, question, family, provider, model, tool_version, state, \
             started_at, ended_at, result_hash) \
             VALUES (?1, ?2, 'gpt', 'codex', 'm', '1', 'closed', ?3, ?3, ?4)",
            params![l, q, at, result],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO series (id, use, question, leg, base, base_artifact, artifact, \
             evaluator_id, protocol_version, judge_lock, opened_at) \
             VALUES (?1, 'compare', ?2, ?3, 'b1', 'a', 'a', 'e', 1, 'k', ?4)",
            params![s, q, l, at],
        )
        .unwrap();
        if i % 6 != 0 {
            tx.execute(
                "INSERT INTO verdict (id, series, outcome, mean, se, jobs_used, jobs, plan, \
                 protocol_version, judge_lock, origin, at) \
                 VALUES (?1, ?2, ?3, 0.5, 0.1, 2, '[]', '{}', 1, 'k', 'measured', ?4)",
                params![
                    format!("v{i}"),
                    s,
                    if i % 7 == 0 { "continue" } else { "accepted" },
                    at
                ],
            )
            .unwrap();
        }
        let claim = |id: String, kind, leg, pool: Option<String>, embargo, withdrawn: bool| {
            tx.execute(
                "INSERT INTO claim (id, kind, statement, origin, written_by, leg, class, pool, \
                 value, embargo, withdrawn, added_at, removed) \
                 VALUES (?1, ?2, 'c', 'measured', 'bench', ?3, 'private', ?4, ?5, ?6, ?7, ?8, 'r')",
                params![id, kind, leg, pool, (i % 13) as f64, embargo, withdrawn, at],
            )
            .unwrap();
        };
        let pool = (i % 4 != 0).then(|| format!("pool{}", i % 211));
        claim(format!("p{i}"), "price", None, pool, None, i % 41 == 0);
        let embargo = (i % 11 == 0).then_some("sealed");
        claim(format!("c{i}"), "card", Some(l), None, embargo, i % 22 == 0);
    }
    tx.commit().unwrap();
}

/// The questions of the prices and the legs held back are those that one query for each of them
/// finds.
#[test]
fn the_quick_reads_agree_with_one_query_per_record() {
    let home = TempDir::new().unwrap();
    large_ledger(home.path(), 400);
    let verified = open_verified_ledger(home.path()).unwrap();
    let ledger = &verified.ledger;
    let db = ledger.connection();

    let status = read_status_view_from(ledger, home.path(), Utc::now()).unwrap();
    assert!(status.open_pools.iter().any(|p| p.question_id.is_some()));
    assert!(status.open_pools.iter().any(|p| p.question_id.is_none()));
    for pool in &status.open_pools {
        let question: Option<String> = db
            .query_row(
                "SELECT (SELECT q.id FROM question q WHERE (q.price = c.id OR q.pool = c.pool) \
                 AND q.state <> 'closed' LIMIT 1) FROM claim c WHERE c.id = ?1",
                [&pool.claim_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pool.question_id, question, "{}", pool.claim_id);
    }

    let feed = build_team_feed(ledger, None, None).unwrap();
    let shown: BTreeSet<&str> = feed
        .items
        .iter()
        .filter(|i| i.kind == "leg_outcome")
        .map(|i| i.record_id.as_str())
        .collect();
    for i in (0..400).filter(|i| i % 50 != 0) {
        let leg = format!("l{i}");
        let held: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM claim WHERE leg = l.id AND embargo IS NOT NULL \
                 AND withdrawn = 0) OR (q.state <> 'closed' AND EXISTS(SELECT 1 FROM series s \
                 WHERE s.leg = l.id AND NOT EXISTS(SELECT 1 FROM verdict v \
                 WHERE v.series = s.id AND v.outcome <> 'continue'))) \
                 FROM leg l JOIN question q ON l.question = q.id WHERE l.id = ?1",
                [&leg],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(shown.contains(leg.as_str()), !held, "{leg}");
    }
}

#[test]
fn five_thousand_legs_are_read_quickly() {
    let home = TempDir::new().unwrap();
    large_ledger(home.path(), 5_000);
    let start = Instant::now();
    let verified = open_verified_ledger(home.path()).unwrap();
    let status = read_status_view_from(&verified.ledger, home.path(), Utc::now()).unwrap();
    let feed = build_team_feed(&verified.ledger, None, None).unwrap();
    let took = start.elapsed();
    assert!(status.open_pools.len() > 4_000 && feed.items.len() > 10_000);
    println!("read in {took:?}");
    // One query per record took about 6 s in the same build, all rows at once about 0.2 s.
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn a_log_without_one_readable_event_is_an_error_and_not_an_empty_ledger() {
    let (home, _, _) = home();
    fs::write(home.path().join("ledger/events.jsonl"), "not json\n").unwrap();
    assert!(open_verified_ledger(home.path()).is_err());
}
