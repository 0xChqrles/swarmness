//! Two goals whose judges share one lock hash: the strategist's snapshot and the team feed show each
//! goal its own results only (`11-goals-and-judges.md` §3, `12-strategist-and-owner-loop.md` §8.1).

use hx_core::{
    build_team_feed, export_filtered_ledger_for_strategist, record_charter, Ledger, PrivacyClass,
    VendorClearance,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const LOCK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."
[done]
text = "The toy score is 10 or more."
"#;

#[test]
fn each_goal_sees_its_own_results() {
    let dir = TempDir::new().unwrap();
    let mut l = Ledger::open(dir.path()).unwrap();
    let mut add = |kind: &str, by: &str, d: Value| {
        l.append(kind, by, d)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    };
    add(
        "artifact.built",
        "bench",
        json!({"hash": "a1", "commit": "c1", "use": "base", "toolchain": "toy", "flags": ""}),
    );
    add(
        "base.changed",
        "bench",
        json!({"id": "b1", "commit": "c1", "artifact": "a1", "origin": "ours", "lineage": "main", "class": "private"}),
    );
    for goal in ["g1", "g2"] {
        record_charter(&mut l, goal, CHARTER, "owner").unwrap();
    }
    let mut add = |kind: &str, by: &str, d: Value| {
        l.append(kind, by, d)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    };
    for (goal, judge) in [("g1", "k1"), ("g2", "k2")] {
        add(
            "judge.changed",
            "owner",
            json!({"id": judge, "goal": goal, "version": 1, "kind": "program", "state": "locked", "lock_hash": LOCK}),
        );
    }
    // The owner's own measurements have no question: the series says whose they are. The third is
    // older than that field, and belongs to neither goal.
    for (n, goal) in [(1, Some("g1")), (2, Some("g2")), (3, None)] {
        let mut series = json!({"id": format!("s{n}"), "use": "candidate", "base": "b1", "base_artifact": "a1",
            "artifact": "a1", "evaluator_id": "e1", "protocol_version": 1, "judge_lock": LOCK});
        if let Some(goal) = goal {
            series["goal"] = json!(goal);
        }
        add("series.opened", "bench", series);
        add(
            "verdict.recorded",
            "bench",
            json!({"id": format!("v{n}"), "series": format!("s{n}"), "outcome": "accepted", "mean": 1.0, "se": 0.1,
                "jobs": [], "plan": {}, "protocol_version": 1, "judge_lock": LOCK, "origin": "measured"}),
        );
        add(
            "calibration.recorded",
            "bench",
            json!({"id": format!("x{n}"), "lineage": "", "evaluator_id": "e1", "error": 0.1,
                "conditions": {}, "series": [format!("s{n}")]}),
        );
    }

    let vendor = VendorClearance {
        provider: "claude".into(),
        family: "claude".into(),
        clearance: PrivacyClass::Private,
        training_switch_off: true,
        training_switch_attested_at: None,
        clearance_attested_value: None,
        clearance_attested_at: None,
        web_search_disabled_required: true,
        reason: String::new(),
    };
    for (goal, verdict, calibration) in [("g1", "v1", "x1"), ("g2", "v2", "x2")] {
        let snapshot = export_filtered_ledger_for_strategist(&l, goal, &vendor).unwrap();
        let ids = |v: Value| -> Vec<String> {
            let rows = v.as_array().unwrap();
            rows.iter()
                .map(|r| r["id"].as_str().unwrap().to_string())
                .collect()
        };
        let seen = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(ids(seen["verdicts"].clone()), [verdict]);
        assert_eq!(ids(seen["relations"].clone()), [calibration]);
        let feed = build_team_feed(&l, Some(goal), None).unwrap();
        let shown: Vec<_> = feed.items.iter().filter(|i| i.kind == "verdict").collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].record_id, verdict);
        assert_eq!(shown[0].goal_id.as_deref(), Some(goal));
    }
}
