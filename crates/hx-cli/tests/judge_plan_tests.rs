//! `hx judge plan` and the checks of a new plan (`11-goals-and-judges.md` §4.3, D43, D56).

mod program_judge;

use hx_bench::supervisor::SupervisorLock;
use program_judge::{charter_with_limit, plan, wire, Setup, CHARTER, LIMIT};

#[test]
fn judge_plan_records_and_adopts_nothing() {
    let s = Setup::new();
    s.goal("g1", CHARTER);
    let before = s.events().len();

    // A file that cannot be read is a missing argument; nothing is written.
    let said = s.exits(2, &["judge", "plan", "g1", "no-such-plan.toml"]);
    assert!(said.contains("no-such-plan.toml"), "{said}");

    // A refused plan: the validator's sentence, exit 1, nothing written.
    let bad = s.write(
        "bad.toml",
        &plan("").replace("decides = true", "decides = false"),
    );
    let said = s.exits(1, &["judge", "plan", "g1", &bad]);
    assert!(said.contains("deciding_stage"), "{said}");
    let good = s.write("plan.toml", &plan(""));
    let said = s.exits(1, &["judge", "plan", "g9", &good]);
    assert!(said.contains("g9"), "{said}");
    let other = s.write("other.toml", &plan("").replace("\"g1\"", "\"g2\""));
    let said = s.exits(1, &["judge", "plan", "g1", &other]);
    assert!(said.contains("'g2'") && said.contains("'g1'"), "{said}");
    assert_eq!(s.events().len(), before);

    // While a supervisor runs, only it writes.
    {
        let _lock = SupervisorLock::acquire(&s.home).unwrap();
        s.exits(3, &["judge", "plan", "g1", &good]);
    }

    let said = s.exits(0, &["judge", "plan", "g1", &good]);
    assert!(said.contains("plan m1 recorded for g1"), "{said}");
    assert!(said.contains("61 seconds"), "{said}");
    assert!(said.contains("next: hx judge adopt m1"), "{said}");
    let recorded = s.events_of("plan.recorded");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["by"], "owner");
    assert_eq!(recorded[0]["data"]["valid"], true);
    assert!(recorded[0]["data"].get("leg").is_none());
    assert!(s.events_of("judge.changed").is_empty());
    assert_eq!(
        s.text("SELECT state FROM goal WHERE id = 'g1'").as_deref(),
        Some("draft")
    );

    // A second plan gets its own id, and the printed id can be adopted.
    assert_eq!(s.json(0, &["judge", "plan", "g1", &good])["plan"], "m2");
    s.exits(0, &["judge", "adopt", "m1"]);
    assert_eq!(s.judge_state("k1"), "proposed");
}

#[test]
fn a_limit_without_a_program_is_refused() {
    let s = Setup::new();
    s.goal("g1", &charter_with_limit());
    let before = s.events().len();
    let good = wire(0.0);
    let refused = |plan_text: &str, words: &[&str]| {
        let file = s.write("plan.toml", plan_text);
        let said = s.exits(1, &["judge", "plan", "g1", &file]);
        for w in words {
            assert!(said.contains(w), "missing '{w}' in: {said}");
        }
    };

    // No wire at all; a wire that measures something else.
    refused(&plan(""), &["tripwire"]);
    refused(
        &plan(&good.replace(LIMIT, "Something else.")),
        &["kept_items", "Something else."],
    );
    // A wire on a gate gives no number.
    refused(
        &plan(&good.replace("stage = \"kept\"", "stage = \"exact\"")),
        &["kept_items", "exact", "gate"],
    );
    // A stage without a program.
    refused(
        &plan(&good.replace("cmd = \"./kept\"\n", "")),
        &[LIMIT, "has no tripwire that measures it"],
    );
    // Two limits, two wires on the first one.
    let two = s.write(
        "two.toml",
        &format!("{}\n[[limit]]\ntext = \"Second.\"\n", charter_with_limit()),
    );
    s.exits(0, &["goal", "new", &two, "--id", "g2"]);
    let twice = format!(
        "{good}\n[[tripwire]]\nid = \"again\"\nstage = \"kept\"\nlimit = \"{LIMIT}\"\nmax_loss = 1\n"
    );
    let file = s.write("plan2.toml", &plan(&twice).replace("\"g1\"", "\"g2\""));
    let said = s.exits(1, &["judge", "plan", "g2", &file]);
    assert!(
        said.contains("limit 'Second.' has no tripwire that measures it"),
        "{said}"
    );
    // A planted case that names a gate that is not there.
    refused(
        &plan(&good.replace("tripwire:kept_items", "gate:nothing")),
        &["fewer", "gate:nothing"],
    );
    assert_eq!(s.events_of("plan.recorded").len(), 0);
    assert_eq!(s.events().len(), before + 1);

    let file = s.write("plan.toml", &plan(&good));
    s.exits(0, &["judge", "plan", "g1", &file]);
}

/// A plan recorded before these checks is adopted only if it passes them.
#[test]
fn adopting_checks_the_limits_too() {
    let s = Setup::new();
    s.goal("g1", &charter_with_limit());
    let text = plan(&wire(0.0).replace("stage = \"kept\"", "stage = \"exact\""));
    let mut ledger = hx_core::Ledger::open(&s.home).unwrap();
    let blob = ledger.store_blob(text.as_bytes()).unwrap();
    ledger
        .append(
            "plan.recorded",
            "runner",
            serde_json::json!({
                "id": "m1", "goal": "g1", "kind": "program", "plan": blob, "leg": "l1", "valid": true
            }),
        )
        .unwrap();
    drop(ledger);
    let said = s.exits(1, &["judge", "adopt", "m1"]);
    assert!(said.contains("kept_items"), "{said}");
    assert!(s.events_of("judge.changed").is_empty());
}
