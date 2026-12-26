//! What the ledger holds toward the done rule of a goal (`11-goals-and-judges.md` §3 & §8, D42, D50).

use hx_core::{
    adopt_measurement_plan, close_charter, done_evidence, done_standing, load_charter,
    parse_and_validate_charter, record_charter, sha256_hex, validate_measurement_plan,
    CharterState, DoneEvidence, DoneRule, Ledger, TypedEvidence,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Add the export"
taste_of = "owner"
[done]
text = "All six checks pass."
[budget]
owner_minutes_per_week = 30
"#;

fn plan(goal: &str, metric: &str, op: &str, value: f64, origin: &str) -> String {
    let kind = if origin == "observed" {
        "blocks"
    } else {
        "program"
    };
    format!(
        r#"
[plan]
goal = "{goal}"
kind = "{kind}"
summary = "Six checks."
[[metric]]
id = "{metric}"
rung = "outcome"
origin = "{origin}"
delay = "24h"
[[metric]]
id = "speed"
rung = "local"
origin = "measured"
[[stage]]
id = "checks"
type = "metric"
part = "working"
cmd = "./run"
metric = "{decides}"
decides = true
needs = "{needs}"
delay_s = 86400
[decision]
smallest_gain = 1
planned_job_error = 0
slots_per_block = 6
done_rule = {{ metric = "{metric}", op = "{op}", value = {value}, origin = "{origin}", rung = "outcome" }}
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
"#,
        decides = if origin == "owner" { "speed" } else { metric },
        needs = if origin == "observed" {
            "world"
        } else {
            "none"
        },
    )
}

struct Home {
    _dir: TempDir,
    l: Ledger,
}

fn lock(judge: &str) -> String {
    sha256_hex(format!("lock of {judge}").as_bytes())
}

impl Home {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let mut home = Self {
            l: Ledger::open(dir.path()).unwrap(),
            _dir: dir,
        };
        home.add(
            "artifact.built",
            "bench",
            json!({"hash": sha256_hex(b"base"), "commit": "c0", "use": "base", "toolchain": "t", "flags": ""}),
        );
        home.add(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c0", "artifact": sha256_hex(b"base"), "origin": "ours",
                "lineage": "main", "class": "private"}),
        );
        home
    }

    fn add(&mut self, kind: &str, by: &str, data: Value) {
        self.l
            .append(kind, by, data)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    }

    /// A goal whose plan was adopted as judge `judge`; the judge is not locked.
    fn goal(&mut self, goal: &str, judge: &str, rule: (&str, &str, f64, &str)) {
        record_charter(&mut self.l, goal, CHARTER, "owner").unwrap();
        self.adopt(goal, judge, 1, rule);
    }

    fn adopt(&mut self, goal: &str, judge: &str, version: u64, rule: (&str, &str, f64, &str)) {
        let text = plan(goal, rule.0, rule.1, rule.2, rule.3);
        let blob = self.l.store_blob(text.as_bytes()).unwrap();
        let valid = validate_measurement_plan(&parse_and_validate_charter(CHARTER).unwrap(), &text)
            .unwrap();
        let id = format!("m{}", judge.trim_start_matches('k'));
        self.add(
            "plan.recorded",
            "runner",
            json!({"id": id, "goal": goal, "kind": valid.plan.plan.kind.as_str(), "plan": blob, "valid": true}),
        );
        adopt_measurement_plan(&mut self.l, goal, &id, judge, version, &valid, "owner").unwrap();
    }

    fn judge(&mut self, goal: &str, judge: &str, version: u64, state: &str) {
        let steps: &[(&str, &str)] = match state {
            "locked" => &[
                ("building", "runner"),
                ("tested", "bench"),
                ("locked", "owner"),
            ],
            state => &[(state, "owner")],
        };
        for (state, by) in steps {
            self.add(
                "judge.changed",
                by,
                json!({"id": judge, "goal": goal, "state": state, "kind": "program", "version": version,
                    "lock_hash": lock(judge)}),
            );
        }
    }

    fn counted_goal(&mut self) {
        self.goal("g1", "k1", ("checks_passed", ">=", 6.0, "measured"));
        self.judge("g1", "k1", 1, "locked");
    }

    /// One version of the work: a question, its series, its verdict and one trial per score.
    fn version(&mut self, n: u32, scores: &[f64]) {
        self.version_with(n, scores, json!({}), json!({}), json!({}));
    }

    fn version_with(&mut self, n: u32, scores: &[f64], question: Value, series: Value, v: Value) {
        let art = sha256_hex(format!("version {n}").as_bytes());
        let with = |mut base: Value, more: Value| {
            for (k, v) in more.as_object().unwrap() {
                base[k] = v.clone();
            }
            base
        };
        let q = json!({"id": format!("q{n}"), "kind": "build", "statement": "work", "class": "private",
            "origin": "owner", "card_allowance": 3, "goal": "g1"});
        self.add("question.created", "owner", with(q, question));
        self.add(
            "artifact.built",
            "bench",
            json!({"hash": art, "commit": format!("c{n}"), "use": "candidate", "toolchain": "t", "flags": ""}),
        );
        let s = json!({"id": format!("s{n}"), "use": "candidate", "question": format!("q{n}"), "base": "b1",
            "base_artifact": sha256_hex(b"base"), "artifact": art, "evaluator_id": "e",
            "protocol_version": 1, "judge_lock": lock("k1")});
        self.add("series.opened", "bench", with(s, series.clone()));
        self.add(
            "job.created",
            "bench",
            json!({"id": format!("j{n}"), "series": format!("s{n}"), "state": "done", "priority": 3, "commit": format!("c{n}")}),
        );
        for (i, score) in scores.iter().enumerate() {
            self.trial(n, i as u32 + 1, *score, false);
        }
        let verdict = json!({"id": format!("v{n}"), "series": format!("s{n}"), "outcome": "accepted",
            "mean": 1.0, "se": 0.0, "jobs": [format!("j{n}")], "plan": {}, "protocol_version": 1,
            "judge_lock": series.get("judge_lock").cloned().unwrap_or(json!(lock("k1"))), "origin": "measured"});
        self.add("verdict.recorded", "bench", with(verdict, v));
    }

    fn trial(&mut self, n: u32, i: u32, score: f64, lead_in: bool) {
        self.add(
            "trial.recorded",
            "bench",
            json!({"id": format!("t{n}{i}{}", u8::from(lead_in)), "job": format!("j{n}"), "index": i, "arm": "c",
                "role": "candidate", "artifact": sha256_hex(format!("version {n}").as_bytes()),
                "lead_in": lead_in, "score": score, "counters": {}}),
        );
    }

    fn reading(&mut self, id: &str, metric: &str, value: f64, more: Value) {
        let mut d = json!({"id": id, "metric": metric, "value": value, "source": "import"});
        for (k, v) in more.as_object().unwrap() {
            d[k] = v.clone();
        }
        self.add("observation.recorded", "watcher", d);
    }

    fn why(&self, goal: &str) -> String {
        let s = done_standing(&self.l, goal).unwrap().unwrap();
        assert!(
            !s.met && s.evidence.is_none() && s.missing.is_none(),
            "{s:?}"
        );
        s.why
    }

    fn refusal(&self, typed: TypedEvidence) -> String {
        done_evidence(&self.l, "g1", &typed).unwrap().unwrap_err()
    }
}

fn record(id: &str) -> TypedEvidence {
    TypedEvidence {
        record: Some(id.to_string()),
        ..TypedEvidence::default()
    }
}

#[test]
fn no_rule_no_standing() {
    let mut h = Home::new();
    record_charter(&mut h.l, "g1", CHARTER, "owner").unwrap();
    assert_eq!(done_standing(&h.l, "g1").unwrap(), None);
}

#[test]
fn the_best_accepted_version_is_the_evidence() {
    let mut h = Home::new();
    h.counted_goal();
    assert_eq!(
        h.why("g1"),
        "no accepted result of checks_passed is recorded for goal g1 yet"
    );

    h.version(1, &[4.0, 4.0]);
    let s = done_standing(&h.l, "g1").unwrap().unwrap();
    assert_eq!((s.met, s.missing), (false, Some(2.0)));
    assert_eq!(s.why, "checks_passed is 4 (v1), and the rule asks for >= 6");
    assert_eq!(h.refusal(TypedEvidence::default()), s.why);

    // A lead-in trial is never counted; a later and lesser version does not lower the best.
    h.version(2, &[6.0, 6.0]);
    h.trial(2, 9, 60.0, true);
    h.version(3, &[5.0]);
    let s = done_standing(&h.l, "g1").unwrap().unwrap();
    assert_eq!((s.met, s.missing), (true, Some(0.0)));
    assert_eq!(s.why, "checks_passed is 6 (v2), and the rule asks for >= 6");
    let ev = s.evidence.unwrap();
    let want = DoneEvidence {
        metric: "checks_passed".into(),
        value: 6.0,
        origin: "measured".into(),
        rung: "outcome".into(),
        record_id: Some("v2".into()),
    };
    assert_eq!(ev, want);

    // What the owner types is compared with it.
    let typed = TypedEvidence {
        value: Some(6.0),
        origin: Some("measured".into()),
        ..record("v2")
    };
    assert_eq!(done_evidence(&h.l, "g1", &typed).unwrap(), Ok(want));
    let typed = |value| TypedEvidence {
        value: Some(value),
        ..TypedEvidence::default()
    };
    assert_eq!(h.refusal(typed(7.0)), "the ledger says 6 (v2), not 7");
    assert_eq!(
        h.refusal(record("v3")),
        "the ledger rests on v2 (6), not on v3"
    );
    let graded = TypedEvidence {
        origin: Some("graded".into()),
        ..TypedEvidence::default()
    };
    assert_eq!(
        h.refusal(graded),
        "the result has origin measured, not graded"
    );
}

#[test]
fn a_result_that_does_not_count_says_why() {
    let q = |v: Value| (v, json!({}), json!({}));
    let s = |v: Value| (json!({}), v, json!({}));
    let v = |v: Value| (json!({}), json!({}), v);
    let cases = [
        (
            q(json!({"goal": "g2"})),
            "v7 belongs to goal g2, not to goal g1",
        ),
        (
            s(json!({"goal": "g2"})),
            "v7 belongs to goal g2, not to goal g1",
        ),
        (
            s(json!({"judge_lock": lock("k0")})),
            "v7 was not given by the locked judge k1",
        ),
        (
            s(json!({"use": "ceiling"})),
            "v7 does not measure a version of the work",
        ),
        (
            q(json!({"kind": "break"})),
            "v7 does not measure a version of the work",
        ),
        (
            v(json!({"tripwire": "old_tests"})),
            "v7 breaks the limit that old_tests watches",
        ),
        (
            v(json!({"outcome": "level"})),
            "v7 was not accepted (level)",
        ),
        (
            v(json!({"rung": "local"})),
            "v7 is a local result, and done needs an outcome",
        ),
        (
            v(json!({"se": 0.5})),
            "a noisy score needs a confirmed base, and no command makes one yet",
        ),
    ];
    for ((question, series, verdict), why) in cases {
        let mut h = Home::new();
        h.counted_goal();
        record_charter(&mut h.l, "g2", CHARTER, "owner").unwrap();
        h.version_with(7, &[9.0, 9.0], question, series, verdict);
        assert_eq!(h.refusal(record("v7")), why);
        assert!(done_standing(&h.l, "g1")
            .unwrap()
            .unwrap()
            .evidence
            .is_none());
    }

    let mut h = Home::new();
    h.counted_goal();
    // Two runs that do not agree are a noisy score too, whatever the error says.
    h.version(1, &[6.0, 7.0]);
    assert_eq!(
        h.why("g1"),
        "a noisy score needs a confirmed base, and no command makes one yet"
    );
    h.version(2, &[]);
    assert_eq!(h.refusal(record("v2")), "v2 has no score that counts");
    assert_eq!(h.refusal(record("c10")), "record c10 does not exist");
    assert_eq!(h.refusal(record("v99")), "record v99 does not exist");
    assert_eq!(
        h.refusal(record("q1")),
        "q1 is neither a result of the judge nor a reading"
    );
}

#[test]
fn a_leg_with_an_undecided_measurement_keeps_its_result_sealed() {
    let mut h = Home::new();
    h.counted_goal();
    h.version_with(1, &[6.0], json!({}), json!({"leg": "l1"}), json!({}));
    let open = json!({"id": "s9", "use": "candidate", "question": "q1", "leg": "l1", "base": "b1",
        "base_artifact": sha256_hex(b"base"), "artifact": sha256_hex(b"version 1"), "evaluator_id": "e",
        "protocol_version": 1, "judge_lock": lock("k1")});
    h.add("series.opened", "bench", open);
    assert_eq!(
        h.why("g1"),
        "v1 is sealed until the judge has ruled on the other measurement of leg l1"
    );
    h.add(
        "question.changed",
        "runner",
        json!({"id": "q1", "state": "closed"}),
    );
    assert!(done_standing(&h.l, "g1").unwrap().unwrap().met);
}

#[test]
fn only_the_judge_in_force_counts() {
    let mut h = Home::new();
    h.goal("g1", "k1", ("checks_passed", ">=", 6.0, "measured"));
    h.version(1, &[6.0]);
    assert_eq!(
        h.why("g1"),
        "goal g1 has no locked judge, so no result counts; lock its judge first"
    );
    h.judge("g1", "k1", 1, "locked");
    assert!(done_standing(&h.l, "g1").unwrap().unwrap().met);

    h.add(
        "freeze.changed",
        "bench",
        json!({"judge": "k1", "frozen": true, "reason": "issue c3 upheld"}),
    );
    assert_eq!(
        h.why("g1"),
        "judge k1 is frozen (issue c3 upheld), so its results do not count"
    );

    // A second version of the judge: what the first one accepted no longer counts.
    h.judge("g1", "k1", 1, "superseded");
    h.adopt("g1", "k2", 2, ("checks_passed", ">=", 6.0, "measured"));
    h.judge("g1", "k2", 2, "locked");
    assert_eq!(h.why("g1"), "v1 was not given by the locked judge k2");

    // A plan is adopted, and its judge is not locked: its rule is not in force.
    h.adopt("g1", "k3", 3, ("pages", ">=", 6.0, "measured"));
    let not_yet = "the done rule comes from plan m3, whose judge k3 is not locked yet";
    assert_eq!(h.why("g1"), not_yet);
}

#[test]
fn an_easier_plan_changes_nothing_before_its_judge_is_locked() {
    let mut h = Home::new();
    h.counted_goal();
    h.version(1, &[4.0]);
    assert!(!done_standing(&h.l, "g1").unwrap().unwrap().met);
    h.adopt("g1", "k2", 2, ("checks_passed", ">=", 3.0, "measured"));
    let not_yet = "the done rule comes from plan m2, whose judge k2 is not locked yet";
    assert_eq!(h.why("g1"), not_yet);
    assert_eq!(h.refusal(TypedEvidence::default()), not_yet);
}

#[test]
fn a_typed_value_that_is_no_number_is_refused() {
    let mut h = Home::new();
    h.counted_goal();
    h.version(1, &[6.0]);
    let typed = TypedEvidence {
        value: Some(f64::NAN),
        ..TypedEvidence::default()
    };
    assert_eq!(h.refusal(typed), "the ledger says 6 (v1), not NaN");
}

#[test]
fn a_smaller_is_better_rule_takes_the_smallest() {
    let mut h = Home::new();
    h.goal("g1", "k1", ("warnings", "<=", 2.0, "measured"));
    h.judge("g1", "k1", 1, "locked");
    h.version(1, &[5.0]);
    h.version(2, &[3.0]);
    h.version(3, &[4.0]);
    let s = done_standing(&h.l, "g1").unwrap().unwrap();
    assert_eq!((s.met, s.missing), (false, Some(1.0)));
    assert_eq!(s.evidence.unwrap().record_id.as_deref(), Some("v2"));
}

#[test]
fn what_is_missing_is_right_in_both_directions() {
    for (op, seen, missing) in [
        (">=", 4.0, 2.0),
        (">=", 9.0, 0.0),
        (">", 5.0, 1.0),
        ("<=", 8.0, 2.0),
        ("<=", 1.0, 0.0),
        ("<", 7.0, 1.0),
        ("==", 4.0, 2.0),
        ("==", 8.0, 2.0),
    ] {
        let rule = DoneRule {
            metric: "m".into(),
            op: op.into(),
            value: 6.0,
            origin: "measured".into(),
            rung: "outcome".into(),
        };
        assert_eq!(rule.missing(seen), missing, "{op} {seen}");
    }
}

#[test]
fn the_latest_explained_reading_of_this_goal_counts() {
    let mut h = Home::new();
    h.goal("g1", "k1", ("subs", ">=", 500.0, "observed"));
    assert_eq!(h.why("g1"), "no explained reading of subs is recorded yet");
    // The only goal that reads this metric: a count of the account needs no action.
    h.reading("o1", "subs", 700.0, json!({}));
    h.reading("o2", "subs", 300.0, json!({}));
    h.reading("o3", "subs", 900.0, json!({"unexplained": true}));
    h.reading("o4", "views", 900.0, json!({}));
    let s = done_standing(&h.l, "g1").unwrap().unwrap();
    assert_eq!((s.met, s.missing), (false, Some(200.0)));
    assert_eq!(s.why, "subs is 300 (o2), and the rule asks for >= 500");
    for (id, why) in [
        ("o3", "o3 is not explained by an action of ours"),
        ("o4", "o4 reads views, not subs"),
    ] {
        assert_eq!(h.refusal(record(id)), why);
    }

    // With a second goal on the same metric, a reading has to say whose it is.
    h.goal("g2", "k2", ("subs", ">=", 500.0, "observed"));
    assert_eq!(
        h.why("g1"),
        "o2 names no goal, and more than one goal reads subs"
    );
    h.reading("o5", "subs", 800.0, json!({"goal": "g2"}));
    h.add(
        "action.changed",
        "release",
        json!({"id": "a1", "goal": "g1", "type": "post", "mode": "manual", "payload": "p", "state": "staged"}),
    );
    h.reading("o6", "subs", 510.0, json!({"action": "a1"}));
    let of = |h: &Home, g: &str| {
        let s = done_standing(&h.l, g).unwrap().unwrap();
        (s.met, s.evidence.unwrap().record_id.unwrap())
    };
    assert_eq!(of(&h, "g1"), (true, "o6".into()));
    assert_eq!(of(&h, "g2"), (true, "o5".into()));
    assert_eq!(
        h.refusal(record("o5")),
        "o5 belongs to goal g2, not to goal g1"
    );

    // The rule of a plan that the owner's change set aside closes nothing.
    h.judge("g1", "k1", 1, "locked");
    assert_eq!(of(&h, "g1"), (true, "o6".into()));
    h.judge("g1", "k1", 1, "superseded");
    assert_eq!(
        h.why("g1"),
        "judge k1 is superseded, and its rule with it; adopt a plan first"
    );
}

#[test]
fn the_share_of_the_owner_is_not_computed_yet() {
    let mut h = Home::new();
    h.goal("g1", "k1", ("preferred", ">=", 0.6, "owner"));
    h.judge("g1", "k1", 1, "locked");
    assert_eq!(h.why("g1"), "no program computes this share yet");
}

#[test]
fn the_closing_keeps_its_evidence_and_an_old_one_still_replays() {
    let mut h = Home::new();
    h.counted_goal();
    h.version(1, &[6.0]);
    let ev = done_evidence(&h.l, "g1", &TypedEvidence::default())
        .unwrap()
        .unwrap();
    let done = CharterState::Done;
    let closed = close_charter(&mut h.l, "g1", done, Some(&ev), None, "owner").unwrap();
    assert_eq!(
        closed.data["evidence"],
        json!({"metric": "checks_passed", "value": 6.0, "origin": "measured", "rung": "outcome", "record_id": "v1"})
    );

    // A closing written before: no evidence in it.
    h.goal("g2", "k2", ("checks_passed", ">=", 6.0, "measured"));
    h.add(
        "charter.changed",
        "owner",
        json!({"id": "g2", "state": "done"}),
    );
    // Another end needs none, and keeps none.
    h.goal("g3", "k3", ("checks_passed", ">=", 6.0, "measured"));
    let ended = CharterState::Ended;
    let ev = close_charter(&mut h.l, "g3", ended, None, None, "owner").unwrap();
    assert!(ev.data.get("evidence").is_none());
    h.l.rebuild().unwrap();
    for (g, state) in [("g1", done), ("g2", done), ("g3", ended)] {
        assert_eq!(load_charter(&h.l, g).unwrap().0, state);
    }
}
