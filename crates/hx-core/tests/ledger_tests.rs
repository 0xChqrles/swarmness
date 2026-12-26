use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;

use hx_core::ledger::all_table_names;
use hx_core::{HxCoreError, Ledger};
use serde_json::{json, Value};
use tempfile::TempDir;

const LOCK_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LOCK_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn setup_base_and_series(ledger: &mut Ledger) -> (String, String, String) {
    let base_art = ledger.store_blob(b"base-binary").unwrap();
    let cand_art = ledger.store_blob(b"cand-binary").unwrap();

    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": base_art,
                "commit": "1111111",
                "use": "base",
                "toolchain": "toy-1",
                "flags": "release",
                "expected_path": "base"
            }),
        )
        .unwrap();
    ledger
        .append(
            "artifact.checked",
            "bench",
            json!({
                "hash": base_art,
                "exact": true,
                "checks": {"full": true}
            }),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": "1111111",
                "artifact": base_art,
                "origin": "public",
                "lineage": "main",
                "class": "open"
            }),
        )
        .unwrap();

    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": cand_art,
                "commit": "2222222",
                "use": "candidate",
                "toolchain": "toy-1",
                "flags": "release",
                "expected_path": "fast"
            }),
        )
        .unwrap();
    ledger
        .append(
            "artifact.checked",
            "bench",
            json!({
                "hash": cand_art,
                "exact": true,
                "checks": {"full": true}
            }),
        )
        .unwrap();

    let s_id = ledger.next_id("s").unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": s_id,
                "use": "candidate",
                "base": "b1",
                "base_artifact": base_art,
                "artifact": cand_art,
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": LOCK_A
            }),
        )
        .unwrap();

    (base_art, cand_art, s_id)
}

#[test]
fn creates_all_17_sqlite_tables() {
    let dir = TempDir::new().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();

    let mut stmt = ledger
        .connection()
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    let found: BTreeSet<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    let expected: BTreeSet<String> = all_table_names().keys().map(|s| (*s).to_string()).collect();
    assert_eq!(expected.len(), 28);
    assert_eq!(found, expected);
    assert!(ledger.verify().unwrap());
}

#[test]
fn append_stamps_monotonic_seq_and_harness_ts() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    // Agent-supplied timestamp inside data must never become the envelope ts.
    let fake_ts = "1999-01-01T00:00:00.000Z";
    let ev1 = ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1, "ts": fake_ts}),
        )
        .unwrap();
    let ev2 = ledger
        .append(
            "bar.read",
            "watcher",
            json!({"bar": 1500.0, "step": 6.5, "in_flight": 0}),
        )
        .unwrap();

    assert_eq!(ev1.v, 1);
    assert_eq!(ev1.seq, 1);
    assert_ne!(ev1.ts, fake_ts);
    assert!(ev1.ts.ends_with('Z'));
    assert_eq!(ev2.seq, 2);

    let bar = ledger.get_state("bar").unwrap().unwrap();
    assert_eq!(bar["bar"], json!(1500.0));
    assert_eq!(bar["step"], json!(6.5));
    assert_eq!(ledger.all_events().unwrap().len(), 2);
}

#[test]
fn blob_store_is_read_only_and_detects_tampering() {
    let dir = TempDir::new().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();

    let payload = b"immutable trial telemetry payload";
    let hash = ledger.store_blob(payload).unwrap();
    assert_eq!(hash.len(), 64);
    assert_eq!(ledger.store_blob(payload).unwrap(), hash);
    assert_eq!(ledger.read_blob(&hash).unwrap(), payload);

    let blob_path = ledger.blobs_dir().join(&hash[0..2]).join(&hash);
    assert!(blob_path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&blob_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444);

        // Temporarily make writable to simulate disk corruption, then verify read_blob catches it.
        fs::set_permissions(&blob_path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&blob_path, b"corrupted bytes").unwrap();
        let err = ledger.read_blob(&hash).unwrap_err();
        assert!(matches!(err, HxCoreError::BlobIntegrity { .. }));
    }

    // Invalid hash format rejected.
    assert!(matches!(
        ledger.read_blob("../etc/passwd"),
        Err(HxCoreError::BlobIntegrity { .. })
    ));
}

#[test]
fn m0_t08_rebuild_gives_byte_for_byte_identical_exports() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    let cfg_blob = ledger.store_blob(b"pack config").unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();
    ledger
        .append(
            "pack.loaded",
            "bench",
            json!({
                "pack_hash": "0123456789abcdef",
                "protocol_version": 1,
                "config": cfg_blob,
                "judge_kind": "program",
                "judge_lock": LOCK_A
            }),
        )
        .unwrap();

    let (base_art, cand_art, s_id) = setup_base_and_series(&mut ledger);

    let q_id = ledger.next_id("q").unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": q_id,
                "kind": "build",
                "statement": "Test candidate",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "base": "b1"
            }),
        )
        .unwrap();

    let brief_blob = ledger.store_blob(b"# brief").unwrap();
    let l_id = ledger.next_id("l").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": l_id,
                "question": q_id,
                "family": "claude",
                "provider": "claude",
                "model": "test-model",
                "tool_version": "1.0.0",
                "base": "b1",
                "commit": "1111111",
                "brief": brief_blob,
                "quota_before": [{"window": "week", "used": 0.1}]
            }),
        )
        .unwrap();

    ledger
        .append(
            "request.received",
            "runner",
            json!({
                "leg": l_id,
                "request": "7f3a",
                "verb": "measure",
                "body": {"v": 1, "id": "7f3a", "verb": "measure", "question": q_id}
            }),
        )
        .unwrap();
    ledger
        .append(
            "request.answered",
            "runner",
            json!({
                "leg": l_id,
                "request": "7f3a",
                "status": "queued",
                "answer": {"v": 1, "id": "7f3a", "status": "queued", "job": "j1"}
            }),
        )
        .unwrap();

    let arms = json!([
        {"name": "a", "role": "base", "artifact": base_art},
        {"name": "b", "role": "copy", "artifact": base_art},
        {"name": "c", "role": "candidate", "artifact": cand_art}
    ]);
    let j1 = ledger.next_id("j").unwrap();
    let j2 = ledger.next_id("j").unwrap();
    for j in [&j1, &j2] {
        ledger
            .append(
                "job.created",
                "bench",
                json!({
                    "id": j,
                    "series": s_id,
                    "state": "queued",
                    "priority": 5,
                    "commit": "2222222",
                    "arms": arms,
                    "order": ["a", "a", "b", "c"]
                }),
            )
            .unwrap();
        ledger
            .append("job.changed", "bench", json!({"id": j, "state": "running"}))
            .unwrap();
        let t_id = ledger.next_id("t").unwrap();
        ledger
            .append(
                "trial.recorded",
                "bench",
                json!({
                    "id": t_id,
                    "job": j,
                    "index": 1,
                    "arm": "c",
                    "artifact": cand_art,
                    "lead_in": false,
                    "score": 1500.6,
                    "process_age_s": 5.0,
                    "setup_s": 1.0,
                    "path": "fast"
                }),
            )
            .unwrap();
        ledger
            .append(
                "job.changed",
                "bench",
                json!({"id": j, "state": "done", "wait_s": 1.0, "held_s": 2.0}),
            )
            .unwrap();
    }

    let v1 = ledger.next_id("v").unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": v1,
                "series": s_id,
                "outcome": "accepted",
                "mean": 0.6,
                "se": 0.1767,
                "jobs": [j1, j2],
                "plan": {
                    "looks": [2, 4, 8],
                    "accept_se": 2.0,
                    "worse_se": 2.0,
                    "job_error": 0.25,
                    "job_error_source": "planned",
                    "null_jobs": 0,
                    "spread_provisional": true,
                    "smallest_gain": 0.3,
                    "blind_spot": null
                },
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "measured"
            }),
        )
        .unwrap();

    ledger
        .append(
            "quota.sampled",
            "runner",
            json!({"provider": "claude", "window": "week", "used": 0.22, "source": "probe"}),
        )
        .unwrap();
    ledger
        .append(
            "calibration.recorded",
            "bench",
            json!({
                "id": "x1",
                "lineage": "main",
                "evaluator_id": "eval-1",
                "local_mean": 1501.9,
                "official_mean": 1500.1,
                "offset": 1.8,
                "error": 0.42,
                "trees": ["u1", "u2"],
                "series": [s_id]
            }),
        )
        .unwrap();
    ledger
        .append(
            "public.seen",
            "watcher",
            json!({
                "id": "u1",
                "tree": "treehash-u1",
                "first_seen": "2027-01-10T20:00:00Z",
                "lineage": "main"
            }),
        )
        .unwrap();
    let patch_blob = ledger.store_blob(b"diff --git").unwrap();
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p1",
                "state": "provisional",
                "patch": patch_blob,
                "switch": "P1",
                "value": 0.6,
                "se": 0.18,
                "base": "b1",
                "verdict": v1,
                "class": "private"
            }),
        )
        .unwrap();
    ledger
        .append(
            "release.changed",
            "release",
            json!({"id": "r1", "tree": "treehash-r1", "state": "staged", "chance": 0.85}),
        )
        .unwrap();

    assert!(ledger.verify().unwrap());

    let verdicts_before = ledger.export_verdicts_canonical().unwrap();
    let all_before = ledger.export_all_tables_canonical().unwrap();

    // Verify D57 fields appear in canonical verdict export.
    let parsed_verdicts: Value = serde_json::from_str(&verdicts_before).unwrap();
    assert_eq!(parsed_verdicts[0]["judge_lock"], json!(LOCK_A));
    assert_eq!(parsed_verdicts[0]["origin"], json!("measured"));

    // Delete SQLite view and reopen + rebuild from events.jsonl alone.
    let view_path = ledger.view_path().to_path_buf();
    drop(ledger);
    fs::remove_file(&view_path).unwrap();
    assert!(!view_path.exists());

    let mut reopened = Ledger::open(dir.path()).unwrap();
    assert!(reopened.verify().unwrap());
    assert_eq!(
        reopened.export_verdicts_canonical().unwrap(),
        verdicts_before
    );
    assert_eq!(reopened.export_all_tables_canonical().unwrap(), all_before);

    // Explicit rebuild also matches byte-for-byte.
    let report = reopened.rebuild().unwrap();
    assert!(report.torn_line.is_none());
    assert_eq!(
        reopened.export_verdicts_canonical().unwrap(),
        verdicts_before
    );
    assert_eq!(reopened.export_all_tables_canonical().unwrap(), all_before);

    // Next id continues monotonically after reopen/rebuild.
    assert_eq!(reopened.next_id("j").unwrap(), "j3");
    assert_eq!(reopened.next_id("v").unwrap(), "v2");
}

#[test]
fn a_job_that_waits_or_runs_again_keeps_no_fault() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (_, _, series) = setup_base_and_series(&mut ledger);
    let job =
        json!({"id": "j1", "series": series, "state": "ready", "priority": 3, "commit": "2222222"});
    ledger.append("job.created", "bench", job).unwrap();
    let fault = |ledger: &Ledger| -> Option<String> {
        let sql = "SELECT fault FROM job WHERE id = 'j1'";
        ledger
            .connection()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    };
    let mut step = |state: &str, reason: Option<&str>| {
        let ev = json!({"id": "j1", "state": state, "reason": reason});
        ledger.append("job.changed", "bench", ev).unwrap();
        fault(&ledger)
    };
    assert_eq!(step("running", None), None);
    // The owner's stop puts it back in the queue.
    assert_eq!(step("ready", Some("owner_stop")), None);
    assert_eq!(step("running", None), None);
    assert_eq!(step("void", Some("lost")).as_deref(), Some("lost"));
}

#[test]
fn torn_last_line_is_archived_truncated_and_reported() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();
    let events_path = ledger.events_path().to_path_buf();
    drop(ledger);

    // Simulate a crash mid-write leaving a partial JSON line without newline.
    let torn_fragment = r#"{"v":1,"seq":2,"ts":"2027-01-10T00:00:00.000Z","type":"bar.re"#;
    {
        let mut f = OpenOptions::new().append(true).open(&events_path).unwrap();
        f.write_all(torn_fragment.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }

    let reopened = Ledger::open(dir.path()).unwrap();
    let repair = reopened.last_repair().expect("expected torn line repair");
    assert_eq!(repair.bytes, torn_fragment.len());
    assert_eq!(repair.repair_event_seq, 2);
    assert!(repair.archive_path.is_file());
    assert_eq!(
        fs::read(&repair.archive_path).unwrap(),
        torn_fragment.as_bytes()
    );
    assert_eq!(
        reopened.read_blob(&repair.fragment_blob).unwrap(),
        torn_fragment.as_bytes()
    );

    let events = reopened.all_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].event_type, "ledger.repaired");
    assert_eq!(events[1].seq, 2);
    assert!(reopened.verify().unwrap());
}

#[test]
fn earlier_corruption_and_seq_gaps_are_rejected_never_guessed() {
    // Case 1: corrupt JSON on line 1 with valid line 2 afterwards.
    let dir1 = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir1.path()).unwrap();
    let ev1 = ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();
    let ev2 = ledger
        .append("bar.read", "watcher", json!({"bar": 100.0, "step": 1.0}))
        .unwrap();
    let events_path = ledger.events_path().to_path_buf();
    drop(ledger);

    let corrupt_content = format!(
        "{{broken json on line 1\n{}\n",
        serde_json::to_string(&ev2).unwrap()
    );
    fs::write(&events_path, corrupt_content).unwrap();
    let err = Ledger::open(dir1.path()).err().expect("must reject");
    assert!(matches!(err, HxCoreError::Corruption { line: 1, .. }));

    // Case 2: seq gap (seq 1 then seq 3).
    let dir2 = TempDir::new().unwrap();
    let ledger2 = Ledger::open(dir2.path()).unwrap();
    let events_path2 = ledger2.events_path().to_path_buf();
    drop(ledger2);

    let mut ev_gap = ev2.clone();
    ev_gap.seq = 3;
    let gap_content = format!(
        "{}\n{}\n",
        serde_json::to_string(&ev1).unwrap(),
        serde_json::to_string(&ev_gap).unwrap()
    );
    fs::write(&events_path2, gap_content).unwrap();
    let err2 = Ledger::open(dir2.path()).err().expect("must reject gap");
    assert!(matches!(err2, HxCoreError::Corruption { line: 2, .. }));

    // Case 3: unknown event type.
    let dir3 = TempDir::new().unwrap();
    let ledger3 = Ledger::open(dir3.path()).unwrap();
    let events_path3 = ledger3.events_path().to_path_buf();
    drop(ledger3);

    let mut ev_unknown = ev2;
    ev_unknown.event_type = "made.up.event".to_string();
    let unk_content = format!(
        "{}\n{}\n",
        serde_json::to_string(&ev1).unwrap(),
        serde_json::to_string(&ev_unknown).unwrap()
    );
    fs::write(&events_path3, unk_content).unwrap();
    let err3 = Ledger::open(dir3.path())
        .err()
        .expect("must reject unknown type");
    assert!(matches!(err3, HxCoreError::Corruption { line: 2, .. }));
}

#[test]
fn enforces_epistemic_rules_in_rust_and_sqlite() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (_, _, s_id) = setup_base_and_series(&mut ledger);

    // 1. Only `by == "bench"` may write `origin == "measured"`.
    let err = ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c1",
                "kind": "fact",
                "statement": "fake measured claim",
                "origin": "measured",
                "evidence": ["s1"],
                "class": "private"
            }),
        )
        .unwrap_err();
    assert!(matches!(err, HxCoreError::Epistemic(_)));

    // Direct SQLite CHECK constraint also blocks non-bench measured claims.
    let sql_err = ledger
        .connection()
        .execute(
            "INSERT INTO claim (id, kind, statement, origin, written_by, class, added_at) \
             VALUES ('c_bad', 'fact', 'bypass', 'measured', 'runner', 'private', '2027-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap_err();
    assert!(sql_err.to_string().contains("CHECK"));

    // Bench CAN write measured claims.
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Ceiling removes alpha",
                "origin": "measured",
                "evidence": [s_id],
                "class": "private",
                "base": "b1",
                "removed": "alpha",
                "value": 2.4
            }),
        )
        .unwrap();

    // 2. Repetition never upgrades origin; origin is immutable on claim.changed.
    for cid in ["c2", "c3"] {
        ledger
            .append(
                "claim.added",
                "runner",
                json!({
                    "id": cid,
                    "kind": "fact",
                    "statement": "Repeated hypothesis",
                    "origin": "guessed",
                    "evidence": [],
                    "class": "private"
                }),
            )
            .unwrap();
    }
    let origins: Vec<String> = ledger
        .connection()
        .prepare("SELECT origin FROM claim WHERE id IN ('c2','c3') ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(origins, vec!["guessed", "guessed"]);

    assert!(matches!(
        ledger.append(
            "claim.changed",
            "runner",
            json!({"id": "c2", "origin": "measured"})
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // 3. Closures: stopped & unresolved verdicts NEVER close; level & worse DO close.
    let plan = json!({
        "looks": [2, 4, 8],
        "accept_se": 2.0,
        "worse_se": 2.0,
        "job_error": 0.25,
        "job_error_source": "planned",
        "null_jobs": 0,
        "spread_provisional": true,
        "smallest_gain": 0.3,
        "blind_spot": null
    });
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_stopped",
                "series": s_id,
                "outcome": "stopped",
                "mean": -0.05,
                "se": 0.18,
                "jobs": ["j1", "j2"],
                "plan": plan,
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "measured"
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_level",
                "series": s_id,
                "outcome": "level",
                "mean": 0.02,
                "se": 0.088,
                "jobs": ["j1", "j2", "j3", "j4", "j5", "j6", "j7", "j8"],
                "plan": plan,
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "measured"
            }),
        )
        .unwrap();

    // Closure citing `stopped` verdict is refused.
    assert!(matches!(
        ledger.append(
            "claim.added",
            "runner",
            json!({
                "id": "c_close_bad",
                "kind": "closure",
                "statement": "Try closing on stopped",
                "origin": "derived",
                "evidence": ["v_stopped"],
                "class": "private",
                "base": "b1",
                "form": "form A",
                "reason": "v_stopped",
                "scope": "base b1, form A",
                "verdict": "v_stopped"
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // Closure missing scope is refused.
    assert!(matches!(
        ledger.append(
            "claim.added",
            "runner",
            json!({
                "id": "c_close_incomplete",
                "kind": "closure",
                "statement": "Missing scope",
                "origin": "derived",
                "evidence": ["v_level"],
                "class": "private",
                "base": "b1",
                "form": "form A",
                "reason": "v_level",
                "verdict": "v_level"
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // Closure citing `level` verdict with all required fields succeeds.
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_close_ok",
                "kind": "closure",
                "statement": "Form A is level on b1",
                "origin": "derived",
                "evidence": ["v_level"],
                "class": "private",
                "base": "b1",
                "form": "form A",
                "reason": "v_level",
                "scope": "base b1, form A",
                "verdict": "v_level"
            }),
        )
        .unwrap();
}

#[test]
fn d57_m0_judge_kind_and_origin_enforcement() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (_, _, s_id) = setup_base_and_series(&mut ledger);

    // pack.loaded refuses unknown judge_kind (M5 allows program|pairwise|blocks).
    assert!(matches!(
        ledger.append(
            "pack.loaded",
            "bench",
            json!({
                "pack_hash": "abc",
                "protocol_version": 1,
                "judge_kind": "custom_invalid",
                "judge_lock": LOCK_A
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // verdict.recorded refuses non-measured origin.
    assert!(matches!(
        ledger.append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_bad_origin",
                "series": s_id,
                "outcome": "worse",
                "mean": -1.0,
                "se": 0.18,
                "jobs": ["j1", "j2"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "graded"
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // verdict.recorded refuses mismatched judge_lock against series.
    assert!(matches!(
        ledger.append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_bad_lock",
                "series": s_id,
                "outcome": "worse",
                "mean": -1.0,
                "se": 0.18,
                "jobs": ["j1", "j2"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": LOCK_B,
                "origin": "measured"
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // Direct SQLite CHECK also refuses invalid verdict origin.
    let sql_err = ledger
        .connection()
        .execute(
            "INSERT INTO verdict \
             (id, series, outcome, mean, se, jobs_used, jobs, plan, protocol_version, judge_lock, origin, at) \
             VALUES ('v_sql', ?1, 'worse', -1.0, 0.2, 2, '[]', '{}', 1, ?2, 'guessed', '2027-01-01T00:00:00.000Z')",
            rusqlite::params![s_id, LOCK_A],
        )
        .unwrap_err();
    assert!(sql_err.to_string().contains("CHECK"));
}

#[test]
fn never_exact_is_sticky_across_commit_and_artifact_hashes() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (base_art, _, _) = setup_base_and_series(&mut ledger);

    let ceil_art_1 = ledger.store_blob(b"ceiling-bin-1").unwrap();
    let ceil_art_2 = ledger.store_blob(b"ceiling-bin-2-rebuilt").unwrap();
    let ceil_commit = "deadbeef";

    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": ceil_art_1,
                "commit": ceil_commit,
                "use": "ceiling",
                "toolchain": "toy-1",
                "flags": "release"
            }),
        )
        .unwrap();

    assert!(ledger.is_never_exact(&ceil_art_1).unwrap());
    assert!(ledger.is_never_exact(ceil_commit).unwrap());

    // Passing artifact.checked never clears never_exact.
    ledger
        .append(
            "artifact.checked",
            "bench",
            json!({"hash": ceil_art_1, "exact": true, "checks": {"full": true}}),
        )
        .unwrap();
    assert!(ledger.is_never_exact(&ceil_art_1).unwrap());

    // Rebuilding the same commit as `candidate` produces a new hash that inherits never_exact.
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": ceil_art_2,
                "commit": ceil_commit,
                "use": "candidate",
                "toolchain": "toy-1",
                "flags": "release"
            }),
        )
        .unwrap();
    assert!(ledger.is_never_exact(&ceil_art_2).unwrap());

    // Candidate series, base promotion, and release are all refused.
    assert!(matches!(
        ledger.append(
            "series.opened",
            "bench",
            json!({
                "id": "s_refused",
                "use": "candidate",
                "base": "b1",
                "base_artifact": base_art,
                "artifact": ceil_art_2,
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": LOCK_A
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));
    assert!(matches!(
        ledger.append(
            "base.changed",
            "bench",
            json!({
                "id": "b_bad",
                "commit": ceil_commit,
                "artifact": ceil_art_2,
                "origin": "ours",
                "lineage": "main",
                "class": "private"
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));
    assert!(matches!(
        ledger.append(
            "release.changed",
            "release",
            json!({
                "id": "r_bad",
                "tree": ceil_commit,
                "state": "staged"
            })
        ),
        Err(HxCoreError::Epistemic(_))
    ));

    // Ceiling series itself IS allowed.
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_ceil",
                "use": "ceiling",
                "base": "b1",
                "base_artifact": base_art,
                "artifact": ceil_art_1,
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "removes": "alpha"
            }),
        )
        .unwrap();
}

#[test]
fn crash_between_append_and_sqlite_update_recovers_on_open() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();
    let events_path = ledger.events_path().to_path_buf();
    drop(ledger);

    // Append a valid seq=2 event directly to events.jsonl without touching SQLite.
    let ev2 = json!({
        "v": 1,
        "seq": 2,
        "ts": "2027-01-10T21:14:03.120Z",
        "type": "bar.read",
        "by": "watcher",
        "data": {"bar": 1505.0, "step": 4.0, "in_flight": 0}
    });
    {
        let mut f = OpenOptions::new().append(true).open(&events_path).unwrap();
        writeln!(f, "{}", serde_json::to_string(&ev2).unwrap()).unwrap();
        f.sync_all().unwrap();
    }

    let reopened = Ledger::open(dir.path()).unwrap();
    assert!(reopened.verify().unwrap());
    let bar = reopened.get_state("bar").unwrap().unwrap();
    assert_eq!(bar["bar"], json!(1505.0));
}

#[test]
fn base_change_marks_old_prices_stale_and_survives_rebuild() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (_, cand_art, s_id) = setup_base_and_series(&mut ledger);

    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c_price",
                "kind": "price",
                "statement": "Ceiling on b1",
                "origin": "measured",
                "evidence": [s_id],
                "class": "private",
                "base": "b1",
                "removed": "alpha",
                "value": 1.5
            }),
        )
        .unwrap();

    let stale_before: i64 = ledger
        .connection()
        .query_row("SELECT stale FROM claim WHERE id = 'c_price'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stale_before, 0);

    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b2",
                "commit": "2222222",
                "artifact": cand_art,
                "origin": "ours",
                "lineage": "main",
                "parent": "b1",
                "class": "private"
            }),
        )
        .unwrap();

    let stale_after: i64 = ledger
        .connection()
        .query_row("SELECT stale FROM claim WHERE id = 'c_price'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stale_after, 1);

    ledger.rebuild().unwrap();
    let stale_rebuilt: i64 = ledger
        .connection()
        .query_row("SELECT stale FROM claim WHERE id = 'c_price'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stale_rebuilt, 1);
}

#[test]
fn verify_detects_missing_blob_and_allows_dropped_blob() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let blob_hash = ledger.store_blob(b"raw stream bytes").unwrap();

    ledger
        .append(
            "pack.loaded",
            "bench",
            json!({
                "pack_hash": "abc",
                "protocol_version": 1,
                "config": blob_hash,
                "judge_kind": "program",
                "judge_lock": LOCK_A
            }),
        )
        .unwrap();
    assert!(ledger.verify().unwrap());

    // Delete blob without recording blob.dropped -> verify() returns false.
    let blob_path = ledger.blobs_dir().join(&blob_hash[0..2]).join(&blob_hash);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&blob_path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    fs::remove_file(&blob_path).unwrap();
    assert!(!ledger.verify().unwrap());

    // Recording blob.dropped restores verify() == true.
    ledger
        .append(
            "blob.dropped",
            "supervisor",
            json!({"hash": blob_hash, "kind": "raw_stream", "reason": "disk"}),
        )
        .unwrap();
    assert!(ledger.verify().unwrap());
}

#[test]
fn meta_mismatch_triggers_automatic_view_rebuild_on_open() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    ledger
        .append("bar.read", "watcher", json!({"bar": 1500.0, "step": 5.0}))
        .unwrap();
    // Corrupt meta.last_line_hash in SQLite view directly.
    ledger
        .connection()
        .execute(
            "UPDATE meta SET value = 'wrong-hash' WHERE key = 'last_line_hash'",
            [],
        )
        .unwrap();
    assert!(!ledger.verify().unwrap());
    drop(ledger);

    // Reopening detects the mismatch and rebuilds view cleanly.
    let reopened = Ledger::open(dir.path()).unwrap();
    assert!(reopened.verify().unwrap());
    let bar = reopened.get_state("bar").unwrap().unwrap();
    assert_eq!(bar["bar"], json!(1500.0));
}

#[test]
fn rebuild_verifies_verdicts_by_replaying_pure_judge() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (base_art, cand_art, s_id) = setup_base_and_series(&mut ledger);

    let arms = json!([
        {"name": "a", "role": "base", "artifact": base_art},
        {"name": "b", "role": "copy", "artifact": base_art},
        {"name": "c", "role": "candidate", "artifact": cand_art}
    ]);

    let j1 = ledger.next_id("j").unwrap();
    let j2 = ledger.next_id("j").unwrap();
    for j in [&j1, &j2] {
        ledger
            .append(
                "job.created",
                "bench",
                json!({
                    "id": j,
                    "series": s_id,
                    "state": "queued",
                    "priority": 5,
                    "commit": "2222222",
                    "arms": arms,
                    "order": ["a", "a", "b", "c"]
                }),
            )
            .unwrap();
        ledger
            .append("job.changed", "bench", json!({"id": j, "state": "running"}))
            .unwrap();
        for (idx, arm, art, score) in [
            (1, "a", &base_art, 1500.0),
            (2, "b", &base_art, 1500.0),
            (3, "c", &cand_art, 1501.0),
        ] {
            let tid = ledger.next_id("t").unwrap();
            ledger
                .append(
                    "trial.recorded",
                    "bench",
                    json!({
                        "id": tid,
                        "job": j,
                        "index": idx,
                        "arm": arm,
                        "artifact": art,
                        "lead_in": false,
                        "score": score,
                        "process_age_s": 5.0,
                        "setup_s": 1.0,
                        "path": "fast"
                    }),
                )
                .unwrap();
        }
        ledger
            .append("job.changed", "bench", json!({"id": j, "state": "done"}))
            .unwrap();
    }

    let trials = ledger.trials_for_series(&s_id).unwrap();
    let plan = hx_judge::VerdictPlan::default_planned();
    let v = hx_judge::judge(&trials, &plan);
    assert_eq!(v.outcome, hx_judge::Outcome::Accepted);

    let vid = ledger.next_id("v").unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": vid,
                "series": s_id,
                "outcome": v.outcome.as_str(),
                "mean": v.mean.unwrap(),
                "se": v.se.unwrap(),
                "jobs": v.jobs,
                "plan": v.plan,
                "protocol_version": 1,
                "judge_lock": LOCK_A,
                "origin": "measured"
            }),
        )
        .unwrap();

    // Clean rebuild produces zero replay mismatches.
    let report = ledger.rebuild().unwrap();
    assert!(
        report.verdict_mismatches.is_empty(),
        "unexpected replay mismatches: {:?}",
        report.verdict_mismatches
    );

    // Tampering with a stored verdict row is caught by verify_verdicts_replay().
    ledger
        .connection()
        .execute("UPDATE verdict SET outcome = 'worse' WHERE id = ?1", [&vid])
        .unwrap();
    let mismatches = ledger.verify_verdicts_replay().unwrap();
    assert_eq!(mismatches.len(), 1);
    assert_eq!(mismatches[0].verdict_id, vid);
    assert!(mismatches[0].detail.contains("outcome"));
}
