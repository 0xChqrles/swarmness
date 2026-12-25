use std::fs;

use hx_core::{
    find_byte_identical_pairs, load_fixtures_dir, load_trial_set, FixtureArm, FixtureJob,
    FixtureTrial, HxCoreError,
};
use tempfile::TempDir;

#[test]
fn loads_trial_set_and_counts_source_line_drops_and_identical_pairs() {
    let dir = TempDir::new().unwrap();
    let set_dir = dir.path().join("trials/sample-set");
    fs::create_dir_all(&set_dir).unwrap();

    fs::write(
        set_dir.join("set.json"),
        r#"{
            "v": 1,
            "set": "sample-set",
            "kind": "null",
            "unit": "unit",
            "synthetic": false,
            "evaluator_id": "eval-1",
            "protocol": "4 rounds, palindromic, one lead-in",
            "jobs": 2,
            "trials": 5
        }"#,
    )
    .unwrap();

    fs::write(
        set_dir.join("jobs.jsonl"),
        concat!(
            r#"{"job":"j1","at":"2027-01-10T21:14:03Z","arms":[{"name":"a","role":"base","artifact":"11aa"},{"name":"b","role":"copy","artifact":"11aa"},{"name":"c","role":"candidate","artifact":null}],"fault":null}"#,
            "\n",
            r#"{"job":"j2","at":"2027-01-10T21:24:03Z","arms":[{"name":"a","role":"base","artifact":null},{"name":"b","role":"copy","artifact":null}],"fault":null}"#,
            "\n",
        ),
    )
    .unwrap();

    fs::write(
        set_dir.join("trials.jsonl"),
        concat!(
            // Lead-in trial (excluded from pair scores).
            r#"{"job":"j1","index":0,"arm":"a","artifact":"11aa","lead_in":true,"score":1498.0,"source_line":"log:1"}"#,
            "\n",
            // Counted trials for identical arms a & b.
            r#"{"job":"j1","index":1,"arm":"a","artifact":"11aa","lead_in":false,"score":1500.1,"source_line":"log:2"}"#,
            "\n",
            r#"{"job":"j1","index":2,"arm":"b","artifact":"11aa","lead_in":false,"score":1500.3,"source_line":"log:3"}"#,
            "\n",
            // Missing source_line -> must be dropped and counted for non-synthetic set.
            r#"{"job":"j1","index":3,"arm":"c","artifact":null,"lead_in":false,"score":1501.0}"#,
            "\n",
            // Blank source_line -> also dropped and counted.
            r#"{"job":"j2","index":1,"arm":"a","artifact":null,"lead_in":false,"score":1500.0,"source_line":"   "}"#,
            "\n",
        ),
    )
    .unwrap();

    // Default for synthetic=false requires source_line -> 2 rows dropped.
    let loaded = load_trial_set(&set_dir, None).unwrap();
    assert_eq!(loaded.jobs.len(), 2);
    assert_eq!(loaded.trials.len(), 3);
    assert_eq!(loaded.dropped_missing_source_line, 2);

    // Strictly 1 byte-identical pair (j1 arms a & b with hash "11aa").
    // j2 has two null-artifact arms and must NEVER form a pair.
    assert_eq!(loaded.identical_pairs.len(), 1);
    let pair = &loaded.identical_pairs[0];
    assert_eq!(pair.job, "j1");
    assert_eq!(pair.artifact, "11aa");
    assert_eq!(pair.arm_a, "a");
    assert_eq!(pair.arm_b, "b");
    assert_eq!(pair.scores_a, vec![1500.1]);
    assert_eq!(pair.scores_b, vec![1500.3]);

    // When require_source_line = Some(false), all 5 rows are kept.
    let loaded_all = load_trial_set(&set_dir, Some(false)).unwrap();
    assert_eq!(loaded_all.trials.len(), 5);
    assert_eq!(loaded_all.dropped_missing_source_line, 0);
}

#[test]
fn byte_identical_pairs_require_non_null_non_empty_hash_and_no_fault() {
    let jobs = vec![
        FixtureJob {
            job: "j_ok".to_string(),
            at: None,
            arms: vec![
                FixtureArm {
                    name: "a".to_string(),
                    role: Some("base".to_string()),
                    artifact: Some("hash_x".to_string()),
                },
                FixtureArm {
                    name: "b".to_string(),
                    role: Some("copy".to_string()),
                    artifact: Some("hash_x".to_string()),
                },
                FixtureArm {
                    name: "c".to_string(),
                    role: Some("candidate".to_string()),
                    artifact: Some("hash_x".to_string()),
                },
            ],
            fault: None,
        },
        FixtureJob {
            job: "j_empty".to_string(),
            at: None,
            arms: vec![
                FixtureArm {
                    name: "a".to_string(),
                    role: Some("base".to_string()),
                    artifact: Some("".to_string()),
                },
                FixtureArm {
                    name: "b".to_string(),
                    role: Some("copy".to_string()),
                    artifact: Some("".to_string()),
                },
            ],
            fault: None,
        },
        FixtureJob {
            job: "j_void".to_string(),
            at: None,
            arms: vec![
                FixtureArm {
                    name: "a".to_string(),
                    role: Some("base".to_string()),
                    artifact: Some("hash_y".to_string()),
                },
                FixtureArm {
                    name: "b".to_string(),
                    role: Some("copy".to_string()),
                    artifact: Some("hash_y".to_string()),
                },
            ],
            fault: Some("foreign_process".to_string()),
        },
    ];
    let trials = vec![
        FixtureTrial {
            job: "j_ok".to_string(),
            index: Some(1),
            arm: "a".to_string(),
            artifact: Some("hash_x".to_string()),
            lead_in: Some(false),
            score: 10.0,
            process_age_s: None,
            setup_s: None,
            path: None,
            source_line: None,
        },
        FixtureTrial {
            job: "j_ok".to_string(),
            index: Some(2),
            arm: "b".to_string(),
            artifact: Some("hash_x".to_string()),
            lead_in: Some(false),
            score: 10.1,
            process_age_s: None,
            setup_s: None,
            path: None,
            source_line: None,
        },
        FixtureTrial {
            job: "j_ok".to_string(),
            index: Some(3),
            arm: "c".to_string(),
            artifact: Some("hash_x".to_string()),
            lead_in: Some(false),
            score: 10.2,
            process_age_s: None,
            setup_s: None,
            path: None,
            source_line: None,
        },
    ];

    let pairs = find_byte_identical_pairs(&jobs, &trials);
    assert_eq!(pairs.len(), 3);
    assert!(pairs
        .iter()
        .all(|p| p.job == "j_ok" && p.artifact == "hash_x"));
}

#[test]
fn malformed_jsonl_row_fails_with_file_and_line_number() {
    let dir = TempDir::new().unwrap();
    let set_dir = dir.path().join("bad-set");
    fs::create_dir_all(&set_dir).unwrap();
    fs::write(
        set_dir.join("set.json"),
        r#"{"v":1,"set":"bad","kind":"null","unit":"u","synthetic":true,"evaluator_id":"toy","protocol":"p","jobs":1,"trials":2}"#,
    )
    .unwrap();
    fs::write(set_dir.join("jobs.jsonl"), r#"{"job":"j1","arms":[]}"#).unwrap();
    fs::write(
        set_dir.join("trials.jsonl"),
        "{\"job\":\"j1\",\"arm\":\"a\",\"score\":1.0}\n{not valid json\n",
    )
    .unwrap();

    let err = load_trial_set(&set_dir, Some(false)).unwrap_err();
    match err {
        HxCoreError::Fixture { path, line, .. } => {
            assert!(path.ends_with("trials.jsonl"));
            assert_eq!(line, 2);
        }
        other => panic!("expected Fixture error, got {other:?}"),
    }
}

#[test]
fn loads_full_fixtures_dir_including_public_items_streams_and_canaries() {
    let dir = TempDir::new().unwrap();

    // Public list case.
    let pub_case = dir.path().join("public-list/panel");
    fs::create_dir_all(&pub_case).unwrap();
    fs::write(
        pub_case.join("01.json"),
        r#"{
            "v": 1,
            "bar": 1500.0,
            "step": 6.5,
            "in_flight": 0,
            "items": [
                {"id": "o-1", "tree": "aaaa", "state": "scored", "score": 1500.8},
                {"id": "o-2", "tree": "bbbb", "state": "scored", "score": 1501.2}
            ]
        }"#,
    )
    .unwrap();

    // Stream case.
    let stream_case = dir.path().join("streams/claude/ok-case");
    fs::create_dir_all(&stream_case).unwrap();
    fs::write(
        stream_case.join("case.json"),
        r#"{
            "v": 1,
            "tool": "claude",
            "tool_version": "2.1.0",
            "case": "ok-case",
            "origin": "documented",
            "expect": {"class": "OK"}
        }"#,
    )
    .unwrap();
    fs::write(stream_case.join("stdout.jsonl"), "{\"type\":\"result\"}\n").unwrap();
    fs::write(stream_case.join("stderr.txt"), "").unwrap();

    // Canaries.
    fs::write(
        dir.path().join("canaries.json"),
        r#"{
            "v": 1,
            "canaries": [
                {"id": "k1", "text": "canary-sample-token", "plant_in": "claim", "class": "private"}
            ]
        }"#,
    )
    .unwrap();

    let summary = load_fixtures_dir(dir.path(), None).unwrap();
    assert_eq!(summary.public_cases.len(), 1);
    assert_eq!(summary.public_items_count, 2);
    assert_eq!(summary.stream_cases.len(), 1);
    assert_eq!(summary.stream_counts_by_tool_class["claude"]["OK"], 1);
    assert_eq!(summary.canaries.len(), 1);
    // 3 tools * 10 classes = 30 slots; 1 covered with documented -> 29 gaps.
    assert_eq!(summary.stream_coverage_gaps.len(), 29);
}
