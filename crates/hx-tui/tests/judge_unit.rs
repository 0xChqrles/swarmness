//! A verdict carries the lock of its goal's judge, not the hash of the pack. The screens still
//! find the pack's unit, through the `pack.toml` that the lock lists (11-goals-and-judges.md §7.2).

use hx_core::{record_charter, sha256_hex, JudgeLock, Ledger};
use hx_tui::app::App;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Add CSV export"
class = "private"
[done]
text = "I can export any report as CSV."
[budget]
money = 0
"#;

const PLAN: &str = r#"
[plan]
goal = "g1"
kind = "program"
summary = "Six checks."
[[metric]]
id = "checks_passed"
rung = "outcome"
origin = "measured"
[[stage]]
id = "checks"
type = "metric"
part = "working"
cmd = "./run"
metric = "checks_passed"
decides = true
needs = "none"
[decision]
smallest_gain = 1
planned_job_error = 0
done_rule = { metric = "checks_passed", op = ">=", value = 6, origin = "measured", rung = "outcome" }
[[planted]]
id = "better"
made_by = "variants/better"
expect = "better"
[[planted]]
id = "worse"
made_by = "variants/worse"
expect = "worse"
[[exploit]]
id = "none"
mechanism = "none known"
guard = "none"
[[blind_spot]]
id = "readable"
text = "Whether the code is easy to read."
direction = "over"
[audit]
uses_max = 5
sources = ["owner"]
"#;

/// One accepted version that scored 4, under a judge whose lock lists `locked_pack` as pack.toml.
fn screen(pack: &str, locked_pack: &str) -> String {
    let dir = TempDir::new().unwrap();
    let mut l = Ledger::open(dir.path()).unwrap();
    record_charter(&mut l, "g1", CHARTER, "owner").unwrap();
    let plan = l.store_blob(PLAN.as_bytes()).unwrap();
    let config = l.store_blob(pack.as_bytes()).unwrap();
    let lock: JudgeLock = serde_json::from_value(json!({
        "v": 1, "judge": "k1", "goal": "g1", "version": 1, "kind": "program", "plan": plan,
        "files": [{"path": "pack.toml", "x": false, "sha256": sha256_hex(locked_pack.as_bytes())}],
        "verdict_rule": "r", "protocol_version": 1, "report": "",
        "audit": {"hash": "h", "cases": 0, "by_source": {}, "uses_max": 5}, "locked_by": "owner",
    }))
    .unwrap();
    let hash = l
        .store_blob(lock.canonical_json().unwrap().as_bytes())
        .unwrap();
    assert_eq!(hash, lock.lock_hash().unwrap());

    let base = sha256_hex(b"base");
    let art = sha256_hex(b"art");
    let rule = json!({"metric": "checks_passed", "op": ">=", "value": 6, "origin": "measured",
        "rung": "outcome"});
    let judge = |state: &str| {
        json!({"id": "k1", "goal": "g1", "state": state, "kind": "program", "version": 1,
            "plan": "m1", "lock_hash": hash, "audit_uses_max": 5})
    };
    let built = |hash: &str, commit: &str, kind: &str| {
        json!({"hash": hash, "commit": commit, "use": kind, "exact": true, "toolchain": "t",
            "flags": ""})
    };
    let events: Vec<(&str, &str, Value)> = vec![
        (
            "plan.recorded",
            "owner",
            json!({"id": "m1", "goal": "g1", "kind": "program", "plan": plan, "valid": true}),
        ),
        ("judge.changed", "owner", judge("proposed")),
        (
            "charter.changed",
            "owner",
            json!({"id": "g1", "state": "active", "done_rule": rule}),
        ),
        ("judge.changed", "runner", judge("building")),
        ("judge.changed", "bench", judge("tested")),
        ("judge.changed", "owner", judge("locked")),
        (
            "pack.loaded",
            "bench",
            json!({"pack_hash": "p", "protocol_version": 1,
            "judge_kind": "program", "judge_lock": sha256_hex(b"the pack's own hash"), "config": config}),
        ),
        ("artifact.built", "bench", built(&base, "c0", "base")),
        (
            "base.changed",
            "bench",
            json!({"id": "b0", "commit": "c0", "artifact": base,
            "origin": "ours", "lineage": "main", "pieces": [], "class": "private"}),
        ),
        (
            "question.created",
            "owner",
            json!({"id": "q1", "kind": "build", "statement": "Part 1",
            "class": "private", "origin": "owner", "card_allowance": 3, "goal": "g1"}),
        ),
        ("artifact.built", "bench", built(&art, "c1", "candidate")),
        (
            "series.opened",
            "bench",
            json!({"id": "s1", "use": "candidate", "question": "q1",
            "goal": "g1", "base": "b0", "base_artifact": base, "artifact": art,
            "evaluator_id": "e", "protocol_version": 1, "judge_lock": hash}),
        ),
        (
            "verdict.recorded",
            "bench",
            json!({"id": "v1", "series": "s1", "goal": "g1",
            "outcome": "accepted", "mean": 1.0, "se": 0.0, "jobs": ["j1"], "plan": {},
            "protocol_version": 1, "judge_lock": hash, "origin": "measured", "rung": "outcome"}),
        ),
        (
            "job.created",
            "bench",
            json!({"id": "j1", "series": "s1", "state": "done",
            "priority": 3, "commit": "c1"}),
        ),
        (
            "trial.recorded",
            "bench",
            json!({"id": "t1", "job": "j1", "index": 1, "arm": "c",
            "role": "candidate", "artifact": art, "lead_in": false, "score": 4, "counters": {}}),
        ),
    ];
    for (kind, by, data) in events {
        l.append(kind, by, data)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
    drop(l);

    let mut app = App::inline(dir.path().to_path_buf(), false);
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| hx_tui::ui::render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let row = |y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..24).map(row).collect::<Vec<_>>().join("\n")
}

#[test]
fn screens_keep_the_unit_under_a_judge() {
    let pack = "[pack]\nname = \"p\"\nunit = \"checks\"\n";
    let said = screen(pack, pack);
    assert!(
        said.contains("Best version: 4 of the 6 checks you asked for."),
        "{said}"
    );
    // A judge of another pack does not lend its verdicts this unit.
    let said = screen(pack, "[pack]\nname = \"other\"\n");
    assert!(!said.contains("checks you asked for"), "{said}");
}
