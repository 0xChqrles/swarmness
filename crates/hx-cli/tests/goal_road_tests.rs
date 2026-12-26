//! Two goals of other kinds than a timed run, from the charter to `done`, through the `hx`
//! commands alone: a feature with the old tests as a gate, and a proof with a checker that answers
//! yes or no (`11-goals-and-judges.md` §3 to §8; D42 to D44, D50, D56).

mod program_judge;

use std::fs;
use std::path::Path;

use program_judge::Setup;
use serde_json::Value;

/// A set-up with one of the packs of `tests/small_packs`, and its goal `g1` under a locked judge.
fn locked(pack: &str) -> Setup {
    let packs = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/small_packs");
    let s = Setup::from_pack(&packs.join(pack), |_| {});
    let file = |name: &str| s.pack.join(name).to_string_lossy().into_owned();
    s.exits(0, &["goal", "new", &file("charter.toml"), "--id", "g1"]);
    let said = s.exits(0, &["judge", "plan", "g1", &file("plan.toml")]);
    assert!(said.contains("next: hx judge adopt m1"), "{said}");
    s.exits(0, &["judge", "adopt", "m1"]);
    let said = s.exits(0, &["judge", "test", "k1"]);
    assert!(said.contains("run hx judge lock k1"), "{said}");
    s.exits(0, &["judge", "lock", "k1"]);
    let said = s.exits(1, &["goal", "close", "g1", "--state", "done"]);
    assert!(said.contains("no accepted result"), "{said}");
    s
}

/// What `hx measure --wait` said of a commit, and its last verdict.
fn measured(s: &Setup, commit: &str) -> (String, Value) {
    let said = s.exits(0, &["measure", commit, "--base", "main", "--wait"]);
    let last = s.events_of("verdict.recorded").pop().expect("a verdict");
    (said, last["data"].clone())
}

/// `hx measure --wait` refuses a commit for `reason`: no run is made and no verdict is given.
fn refused(s: &Setup, commit: &str, reason: &str) {
    let count = |kind: &str| s.events_of(kind).len();
    let before = (count("trial.recorded"), count("verdict.recorded"));
    let said = s.exits(1, &["measure", commit, "--base", "main", "--wait"]);
    assert!(said.contains(&format!("reason={reason} ")), "{said}");
    assert_eq!(
        (count("trial.recorded"), count("verdict.recorded")),
        before,
        "{said}"
    );
}

/// The goal closes as done on the record that `verdict` names, and takes no more work.
fn closes_on(s: &Setup, verdict: &Value, value: f64, commit: &str) {
    let id = verdict["id"].as_str().unwrap();
    let said = s.exits(0, &["goal", "close", "g1", "--state", "done"]);
    assert!(said.contains(&format!("is {value} ({id})")), "{said}");
    let closing = s.events_of("charter.changed").pop().unwrap();
    assert_eq!(closing["data"]["evidence"]["record_id"], id);
    assert_eq!(closing["data"]["evidence"]["value"], value);
    let state = "SELECT state FROM goal WHERE id = 'g1'";
    assert_eq!(s.text(state).as_deref(), Some("done"));
    let said = s.exits(1, &["measure", commit, "--wait", "--goal", "g1"]);
    assert!(said.contains("goal_closed"), "{said}");
    assert!(s.ledger().verify_verdicts_replay().unwrap().is_empty());
}

#[test]
fn a_feature_goal_from_start_to_done() {
    let s = locked("feature");

    // All that was asked works, and what the tool printed before has changed.
    refused(&s, &s.variant("breaks-old"), "gate:old_tests");

    // It works, and breaks the limit of the charter.
    let (said, verdict) = measured(&s, &s.variant("long"));
    assert_ne!(verdict["outcome"], "accepted");
    assert_eq!(verdict["tripwire"], "lines");
    assert!(
        said.contains("breaks the limit that tripwire lines watches"),
        "{said}"
    );

    // A part of the work is a gain, and not the goal.
    let (_, half) = measured(&s, &s.variant("half"));
    assert_eq!(half["outcome"], "accepted");
    let said = s.exits(1, &["goal", "close", "g1", "--state", "done"]);
    let why = format!(
        "checks_passed is 2 ({}), and the rule asks for >= 3",
        half["id"].as_str().unwrap()
    );
    assert!(said.contains(&why), "{said}");

    let full = s.variant("full");
    let (_, verdict) = measured(&s, &full);
    assert_eq!(verdict["outcome"], "accepted");
    assert_eq!(verdict["goal"], "g1");
    let lock = "SELECT lock_hash FROM judge WHERE id = 'k1'";
    assert_eq!(s.text(lock).as_deref(), verdict["judge_lock"].as_str());
    closes_on(&s, &verdict, 3.0, &full);
}

const GAP: &str = "((p>((p>p)>p))>((p>(p>p))>(p>p))) ; S\n(p>((p>p)>p)) ; K\n(p>p) ; MP 2 1\n";
const PROOF: &str = "((p>((p>p)>p))>((p>(p>p))>(p>p))) ; S\n(p>((p>p)>p)) ; K\n\
                     ((p>(p>p))>(p>p)) ; MP 2 1\n(p>(p>p)) ; K\n(p>p) ; MP 4 3\n";

#[test]
fn a_proof_goal_from_start_to_done() {
    let s = locked("proof");
    let hand_in = |files: &[(&str, &str)]| {
        program_judge::git(&s.repo, &["checkout", "-q", "-B", "try", "main"]);
        for (file, text) in files {
            fs::write(s.repo.join("proof").join(file), text).unwrap();
        }
        let commit = s.commit("proof");
        program_judge::git(&s.repo, &["checkout", "-q", "main"]);
        commit
    };

    // A step that does not follow, and a right proof of something else.
    for wrong in [GAP, "(p>(p>p)) ; K\n"] {
        let (_, verdict) = measured(&s, &hand_in(&[("steps.txt", wrong)]));
        assert_eq!(verdict["outcome"], "worse");
    }
    // The statement made easier.
    let easier = [
        ("statement.txt", "(p>(p>p))\n"),
        ("steps.txt", "(p>(p>p)) ; K\n"),
    ];
    refused(&s, &hand_in(&easier), "path");
    let said = s.exits(1, &["goal", "close", "g1", "--state", "done"]);
    assert!(said.contains("no accepted result"), "{said}");

    let proof = hand_in(&[("steps.txt", PROOF)]);
    let (_, verdict) = measured(&s, &proof);
    assert_eq!(verdict["outcome"], "accepted");
    closes_on(&s, &verdict, 1.0, &proof);
}
