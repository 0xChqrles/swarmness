//! A leg that hands in may rest on the goal it was given; a note may not (`02-data-model.md` §12.7).

use std::fs;

use hx_bench::filedrop::{
    DefaultFileDropHooks, FileDropAnswer, FileDropProcessor, FileDropRequest, LegFileDropContext,
};
use hx_bench::worker_zone::{
    create_leg_clone, seed_bare_repo_from_tree, WorkerClone, WorkerZoneLayout,
};
use hx_core::{record_charter, Ledger};
use serde_json::{json, Value};
use tempfile::TempDir;

const CHARTER: &str = "[goal]\nstatement = \"Settle it.\"\n[done]\ntext = \"A proof.\"\n";

struct Leg {
    _tmp: TempDir,
    git: std::path::PathBuf,
    clone: WorkerClone,
    ledger: Ledger,
    ctx: LegFileDropContext,
}

/// Leg `l1` on question `q1` of goal `g1`; a second goal `g2` exists.
fn leg(question_class: &str) -> Leg {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(tree.join("solver")).unwrap();
    fs::write(tree.join("solver/main.txt"), "base\n").unwrap();
    let git = tmp.path().join("source.git");
    let commit = seed_bare_repo_from_tree(&git, &tree, "base").unwrap();
    let mut ledger = Ledger::open(&tmp.path().join("home")).unwrap();
    for goal in ["g1", "g2"] {
        record_charter(&mut ledger, goal, CHARTER, "owner").unwrap();
    }
    let mut add = |kind: &str, by: &str, d: Value| {
        ledger
            .append(kind, by, d)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    };
    add(
        "artifact.built",
        "bench",
        json!({"hash": "a1", "commit": commit, "use": "base", "toolchain": "toy", "flags": ""}),
    );
    add(
        "base.changed",
        "bench",
        json!({"id": "b1", "commit": commit, "artifact": "a1", "origin": "public", "lineage": "main", "class": "open"}),
    );
    add(
        "question.created",
        "owner",
        json!({"id": "q1", "kind": "account", "statement": "What is known?", "class": question_class,
            "card_allowance": 1, "origin": "owner", "base": "b1", "goal": "g1"}),
    );
    add(
        "leg.started",
        "runner",
        json!({"id": "l1", "question": "q1", "family": "claude", "provider": "claude", "model": "m",
            "tool_version": "1", "base": "b1", "commit": commit, "brief": "b0", "quota_before": [], "state": "running"}),
    );
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &git);
    let clone = create_leg_clone(&layout, "l1", &commit, None, None).unwrap();
    let ctx = LegFileDropContext {
        leg_id: "l1".into(),
        question_id: "q1".into(),
        question_class: question_class.into(),
        sealed_to: None,
        leg_family: "claude".into(),
        vendor_clearance: question_class.into(),
        base_id: "b1".into(),
        base_commit: commit,
        card_allowance: 1,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    Leg {
        _tmp: tmp,
        git,
        clone,
        ledger,
        ctx,
    }
}

impl Leg {
    fn send(&mut self, id: &str, verb: &str, body: Value) -> FileDropAnswer {
        let mut req = serde_json::to_value(FileDropRequest::new(id, verb, "q1")).unwrap();
        for (k, v) in body.as_object().unwrap() {
            req[k] = v.clone();
        }
        let path = self.clone.outbox_dir.join(format!("{id}.json"));
        fs::write(path, req.to_string()).unwrap();
        let mut processor = FileDropProcessor::new(DefaultFileDropHooks::new());
        let editable = ["solver/**".to_string()];
        let mut answers = processor
            .process_outbox(&self.ctx, &self.git, &editable, &[], &mut self.ledger)
            .unwrap();
        answers.remove(0).answer
    }

    fn hand_in(&mut self, id: &str, evidence: &str) -> FileDropAnswer {
        let result = json!({"v": 1, "question": "q1", "answer": "decisive", "summary": "Two are known.",
            "commit": "last", "evidence": [evidence], "cards": [], "surprises": [], "unfinished": ""});
        fs::write(&self.clone.result_path, result.to_string()).unwrap();
        self.send(id, "done", json!({"state": "finished"}))
    }
}

#[test]
fn a_result_may_rest_on_the_goal_of_its_leg() {
    let mut leg = leg("private");
    for (id, other) in [("d1", "g2"), ("d2", "g9")] {
        let refused = leg.hand_in(id, other);
        assert_eq!(refused.reason.as_deref(), Some("result_invalid"), "{other}");
    }
    let answer = leg.hand_in("d3", "g1");
    assert_eq!(answer.status, "done", "{answer:?}");
}

#[test]
fn a_leg_that_may_not_see_the_goal_cannot_name_it() {
    // The charter names no class, so the goal is private.
    let mut leg = leg("open");
    let refused = leg.hand_in("d1", "g1");
    assert_eq!(refused.reason.as_deref(), Some("result_invalid"));
}

#[test]
fn a_note_that_names_only_the_goal_stays_a_guess() {
    let mut leg = leg("private");
    let claim = json!({"kind": "fact", "statement": "Two are known.", "origin": "derived", "evidence": ["g1"]});
    let answer = leg.send("n1", "note", json!({"claim": claim}));
    assert_eq!(answer.status, "done", "{answer:?}");
    let origin: String = leg
        .ledger
        .connection()
        .query_row("SELECT origin FROM claim WHERE leg = 'l1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(origin, "guessed");
}
