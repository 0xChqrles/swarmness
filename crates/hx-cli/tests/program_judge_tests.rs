//! A goal judged by a program, through the `hx` commands: plan, adopt, test, lock, measure
//! (`11-goals-and-judges.md` §4 to §7, §12; D43, D44, D47, D56, D57).

mod program_judge;

use std::fs;

use program_judge::{
    add_kept_items, charter_with_limit, plan, wire, write_exe, Setup, CHARTER, LIMIT,
};
use serde_json::{json, Value};

#[test]
fn measure_names_its_goal() {
    let s = Setup::new();
    let gain = s.variant("gain-1.2");
    s.goal("g1", CHARTER);

    // The only open goal is used and printed. It has no locked judge.
    let said = s.exits(1, &["measure", &gain, "--base", "main", "--wait"]);
    assert!(said.contains("goal: g1"), "{said}");
    assert!(
        said.contains("no_judge: goal 'g1' has no locked judge"),
        "{said}"
    );
    // What is refused leaves no base behind.
    assert!(s.events_of("base.changed").is_empty());

    s.goal("g2", CHARTER);
    let before = s.events().len();
    let said = s.exits(2, &["measure", &gain, "--base", "main", "--wait"]);
    assert!(said.contains("g1") && said.contains("g2") && said.contains("--goal"));
    let said = s.exits(1, &["measure", &gain, "--wait", "--goal", "g9"]);
    assert!(said.contains("goal g9 does not exist"), "{said}");
    assert_eq!(s.events().len(), before);

    s.exits(0, &["goal", "close", "g2", "--state", "stopped"]);
    let said = s.exits(1, &["measure", &gain, "--wait", "--goal", "g2"]);
    assert!(said.contains("goal_closed"), "{said}");
    s.exits(0, &["goal", "close", "g1", "--state", "stopped"]);
    let said = s.exits(1, &["measure", &gain, "--base", "main", "--wait"]);
    assert!(said.contains("no_charter"), "{said}");
    assert!(s.events_of("verdict.recorded").is_empty());
    assert!(s.events_of("trial.recorded").is_empty());
}

#[test]
fn the_first_measure_of_a_goal_names_its_base() {
    let s = Setup::new();
    s.locked(CHARTER, &plan(""));
    // Two commits: the parent of the last is the first one's work, not the start.
    let step = s.variant("gain-0.6");
    program_judge::git(&s.repo, &["checkout", "-q", "-B", "more", &step]);
    let last = s.commit("more");
    let said = s.exits(2, &["measure", &last, "--wait"]);
    assert!(said.contains("name the commit that the work starts from with --base"));
    assert!(s.events_of("base.changed").is_empty());

    // A start that is not the tree that the judge was tested on is refused, and not recorded.
    program_judge::git(&s.repo, &["checkout", "-q", "-B", "other", "main"]);
    fs::write(s.repo.join("extra.txt"), "x\n").unwrap();
    let other = s.commit("other");
    let said = s.exits(1, &["measure", &last, "--base", &other, "--wait"]);
    assert!(
        said.contains("path: ") && said.contains("extra.txt"),
        "{said}"
    );
    assert!(s.events_of("base.changed").is_empty());

    s.exits(0, &["measure", &last, "--base", "main", "--wait"]);
    // From then on the recorded base is used.
    s.exits(0, &["measure", &step, "--wait"]);
}

#[test]
fn an_audit_stage_that_nothing_runs_stops_the_lock() {
    let s = Setup::new();
    s.goal("g1", CHARTER);
    let audit =
        "\n[[stage]]\nid = \"later\"\ntype = \"gate\"\npart = \"audit\"\ncmd = \"./check\"\n\
                 needs = \"none\"\ncost = { seconds = 1 }\n";
    s.adopt("g1", &plan(audit));
    let report = s.json(1, &["judge", "test", "k1"]);
    let (status, detail) = test_of(&report, "J-03");
    assert_eq!(status, "not_run", "{detail}");
    assert!(
        detail.contains("no command runs the audit stage 'later' yet"),
        "{detail}"
    );
}

#[test]
fn a_pack_that_changes_during_its_test_has_no_report() {
    let s = Setup::with_pack(|pack| {
        let count = pack.join("count.txt").display().to_string();
        write_exe(
            &pack.join("kept"),
            &format!("#!/bin/sh\necho x >> '{count}'\necho '{{\"v\":1,\"value\":5}}'\n"),
        );
        fs::write(pack.join("count.txt"), "").unwrap();
        let fewer = pack.join("variants/fewer/solver");
        fs::create_dir_all(&fewer).unwrap();
        fs::write(fewer.join("items.txt"), "a\n").unwrap();
    });
    s.goal("g1", &charter_with_limit());
    s.adopt("g1", &plan(&wire(0.0)));
    let said = s.exits(1, &["judge", "test", "k1"]);
    assert!(
        said.contains("'count.txt' changed during the test; run it again"),
        "{said}"
    );
    assert!(s.events_of("judge.tested").is_empty());
}

#[test]
fn the_owner_reads_what_the_lock_leaves_open() {
    let s = Setup::new();
    s.goal("g1", CHARTER);
    s.adopt("g1", &plan(""));
    let said = s.exits(0, &["judge", "test", "k1"]);
    assert!(said.contains("run hx judge lock k1"), "{said}");
    let said = s.exits(0, &["judge", "lock", "k1"]);
    assert!(
        said.contains("number_in_source") && said.contains("the plan names nothing that stops it"),
        "{said}"
    );
    let open = said
        .lines()
        .find(|l| l.starts_with("the lock does not cover: "));
    let open = open.expect("the files that the lock leaves out");
    assert!(
        open.contains("CONTRACT.md") && open.contains("plan.toml"),
        "{open}"
    );
    assert!(!open.contains("noise.toml"), "{open}");

    let said = s.exits(1, &["judge", "lock", "k1"]);
    assert!(
        said.contains("judge k1 is locked; record a new plan to change it"),
        "{said}"
    );
    // The same id twice is no second goal.
    let file = s.write("again.toml", CHARTER);
    let said = s.exits(1, &["goal", "new", &file, "--id", "g1"]);
    assert!(said.contains("goal g1 exists already"), "{said}");
}

/// Status and detail of one test of a report.
fn test_of(report: &Value, id: &str) -> (String, String) {
    let tests = report["report"]["tests"].as_array().expect("tests");
    let t = tests.iter().find(|t| t["id"] == id).expect(id);
    let word = |key: &str| t[key].as_str().unwrap().to_string();
    (word("status"), word("detail"))
}

#[test]
fn program_suite_names_twelve_tests() {
    let s = Setup::with_pack(add_kept_items);
    s.goal("g1", &charter_with_limit());
    s.adopt("g1", &plan(&wire(0.0)));
    let before = s.events().len();

    let report = s.json(0, &["judge", "test", "k1", "--seed", "7"]);
    let tests = report["report"]["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 12, "{report}");
    for id in ["J-01", "J-02", "J-03", "J-05", "J-07", "J-10", "J-12"] {
        let (status, detail) = test_of(&report, id);
        assert_eq!(status, "pass", "{id}: {detail}");
    }
    for id in ["J-04", "J-06", "J-08", "J-09", "J-11"] {
        let (status, detail) = test_of(&report, id);
        assert_eq!(status, "not_applicable", "{id}: {detail}");
        assert!(!detail.is_empty(), "{id}");
    }
    assert_eq!(report["report"]["seed"], 7);
    assert_eq!(report["report"]["tripwires"][0]["reference"], 5.0);
    assert_eq!(s.judge_state("k1"), "tested");
    // The runs of the suite stay out of the owner's ledger.
    let added: Vec<String> = s.events()[before..]
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(added, ["judge.changed", "judge.tested", "judge.changed"]);

    let said = s.exits(0, &["judge", "test", "k1", "--seed", "7"]);
    assert!(said.contains("seed 7"), "{said}");
    assert!(said.contains("J-02 pass"), "{said}");
}

#[test]
fn a_judge_without_a_plan_is_not_tested() {
    let s = Setup::new();
    s.goal("g1", CHARTER);
    hx_core::Ledger::open(&s.home)
        .unwrap()
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k1", "goal": "g1", "state": "proposed", "kind": "program", "version": 1}),
        )
        .unwrap();
    let report = s.json(1, &["judge", "test", "k1"]);
    for id in ["J-02", "J-05"] {
        let want = (
            "not_run".to_string(),
            "the plan has no planted case".to_string(),
        );
        assert_eq!(test_of(&report, id), want);
    }
    assert_eq!(s.judge_state("k1"), "proposed");
    s.exits(1, &["judge", "lock", "k1"]);
}

#[test]
fn a_planted_bad_case_that_passes_blocks_the_lock() {
    let s = Setup::new();
    s.goal("g1", CHARTER);
    let bad = "\n[[planted]]\nid = \"bad\"\nmade_by = \"variants/gain-1.2\"\nexpect = \"worse\"\n";
    s.adopt("g1", &plan(bad));
    let report = s.json(1, &["judge", "test", "k1"]);
    let (status, detail) = test_of(&report, "J-05");
    assert_eq!(status, "fail");
    assert!(detail.contains("'bad' was accepted"), "{detail}");
    assert_eq!(s.judge_state("k1"), "proposed");
    s.exits(1, &["judge", "lock", "k1"]);
}

#[test]
fn a_wire_must_catch_a_planted_case_and_answer_twice_the_same() {
    // No planted case names the wire: nothing shows that it can catch anything.
    let s = Setup::with_pack(add_kept_items);
    s.goal("g1", &charter_with_limit());
    let mute = wire(0.0).replace("caught_by = \"tripwire:kept_items\"\n", "");
    s.adopt("g1", &plan(&mute));
    let report = s.json(1, &["judge", "test", "k1"]);
    let (status, detail) = test_of(&report, "J-03");
    assert_eq!(status, "not_run", "{detail}");
    assert!(detail.contains("kept_items"), "{detail}");

    // Two answers for one tree are no level.
    let s = Setup::with_pack(|pack| {
        add_kept_items(pack);
        write_exe(
            &pack.join("kept"),
            "#!/usr/bin/env python3\nimport time\nprint('{\"v\":1,\"value\":%d}' % time.time_ns())\n",
        );
    });
    s.goal("g1", &charter_with_limit());
    s.adopt("g1", &plan(&wire(0.0)));
    let report = s.json(1, &["judge", "test", "k1"]);
    let (status, detail) = test_of(&report, "J-03");
    assert_eq!(status, "fail", "{detail}");
    assert!(detail.contains("on the same tree"), "{detail}");
}

#[test]
fn a_program_that_a_leg_can_write_is_not_run() {
    let s = Setup::with_pack(|pack| {
        fs::create_dir(pack.join("judge")).unwrap();
        let planter = "#!/bin/sh\ntouch \"$HX_PACK_DIR/../ran\"\nmkdir -p \"$2/solver\"\n\
                       cp \"$HX_PACK_DIR/variants/slow-1/solver/toy.toml\" \"$2/solver/\"\n";
        write_exe(&pack.join("judge/plant"), planter);
        write_exe(&pack.join("plant"), planter);
        let toml = fs::read_to_string(pack.join("pack.toml")).unwrap();
        fs::write(
            pack.join("pack.toml"),
            toml.replace("[judge]\n", "[judge]\neditable = [\"judge/**\"]\n"),
        )
        .unwrap();
    });
    s.goal("g1", CHARTER);
    let planted = |by: &str| {
        format!("\n[[planted]]\nid = \"made\"\nmade_by = \"{by}\"\nexpect = \"worse\"\n")
    };
    let ran = s.pack.parent().unwrap().join("ran");

    s.adopt("g1", &plan(&planted("judge/plant")));
    let report = s.json(1, &["judge", "test", "k1"]);
    let (status, detail) = test_of(&report, "J-02");
    assert_eq!(status, "not_run", "{detail}");
    assert!(
        detail.contains("'judge/plant' matches judge.editable"),
        "{detail}"
    );
    assert!(!ran.exists());

    s.adopt("g1", &plan(&planted("plant")));
    let report = s.json(0, &["judge", "test", "k2"]);
    assert_eq!(test_of(&report, "J-02").0, "pass");
    assert!(ran.exists());
}

/// Adopts `plan` and marks its judge tested with `report`, as an earlier `hx` left it.
fn tested_before(s: &Setup, charter: &str, plan: &str, report: &str) {
    s.goal("g1", charter);
    let mut l = hx_core::Ledger::open(&s.home).unwrap();
    let (_, charter, _, _) = hx_core::load_charter(&l, "g1").unwrap();
    let valid = hx_core::validate_measurement_plan(&charter, plan).unwrap();
    let blob = l.store_blob(plan.as_bytes()).unwrap();
    let kind = valid.plan.plan.kind.as_str();
    let recorded = json!({"id": "m1", "goal": "g1", "kind": kind, "plan": blob, "valid": true});
    l.append("plan.recorded", "owner", recorded).unwrap();
    hx_core::adopt_measurement_plan(&mut l, "g1", "m1", "k1", 1, &valid, "owner").unwrap();
    let report = l.store_blob(report.as_bytes()).unwrap();
    for (state, by) in [("building", "runner"), ("tested", "bench")] {
        let ev = json!({"id": "k1", "goal": "g1", "state": state, "report": report});
        l.append("judge.changed", by, ev).unwrap();
    }
}

#[test]
fn a_report_that_leaves_tests_out_is_not_locked() {
    let s = Setup::new();
    // What `hx judge test` stored before: no list of tests.
    let old = r#"{"v":1,"judge_id":"k1","goal_id":"g1","kind":"program","conformance_passed":true,
        "failed":[],"not_run":[],"not_applicable":["J-09"],"all_applicable_passed":true}"#;
    tested_before(&s, CHARTER, &plan(""), old);
    let before = s.events().len();
    let said = s.exits(1, &["judge", "lock", "k1"]);
    assert!(
        said.contains("the report of k1 names 0 tests of 12; run hx judge test k1"),
        "{said}"
    );
    assert_eq!(s.events().len(), before);
    // The words of the way out hold.
    s.exits(0, &["judge", "test", "k1"]);
    // The report speaks for the files that were tested, not for others.
    let run = fs::read_to_string(s.pack.join("run")).unwrap();
    fs::write(s.pack.join("run"), format!("{run}\n# changed\n")).unwrap();
    let said = s.exits(1, &["judge", "lock", "k1"]);
    assert!(
        said.contains("the pack changed since k1 was tested"),
        "{said}"
    );
    fs::write(s.pack.join("run"), run).unwrap();
    s.exits(0, &["judge", "lock", "k1"]);
    let lock: Value = {
        let l = s.ledger();
        let hash = s
            .text("SELECT lock_hash FROM judge WHERE id = 'k1'")
            .unwrap();
        serde_json::from_slice(&l.read_blob(&hash).unwrap()).unwrap()
    };
    let files: Vec<&str> = lock["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    for file in ["pack.toml", "build", "check", "run"] {
        assert!(files.contains(&file), "{files:?}");
    }
    let before = s.events().len();
    let said = s.exits(1, &["judge", "test", "k1"]);
    assert!(
        said.contains("judge k1 is locked; record a new plan to change it"),
        "{said}"
    );
    assert_eq!(s.events().len(), before);
}

#[test]
fn a_limit_that_nothing_reads_stops_the_lock() {
    let s = Setup::new();
    // A plan that was adopted before its limits were checked: the wire sits on the timed run.
    let blind = plan(&format!(
        "\n[[tripwire]]\nid = \"kept_items\"\nstage = \"timed\"\nlimit = \"{LIMIT}\"\nmax_loss = 0\n"
    ));
    tested_before(&s, &charter_with_limit(), &blind, "{}");
    let before = s.events().len();
    let said = s.exits(1, &["judge", "lock", "k1"]);
    assert!(
        said.contains(&format!("no program reads this limit: {LIMIT}")),
        "{said}"
    );
    assert_eq!(s.events().len(), before);
}

#[test]
fn locking_again_supersedes_and_names_what_to_judge_again() {
    let s = Setup::new();
    s.locked(CHARTER, &plan(""));
    let gain = s.variant("gain-1.2");
    s.exits(0, &["measure", &gain, "--base", "main", "--wait"]);
    let open = s.variant("gain-0.6");
    s.exits(0, &["measure", &open, "--base", "main"]);

    assert_eq!(
        s.adopt("g1", &plan("\n[cost]\nowner_minutes_setup = 1\n")),
        "k2"
    );
    s.exits(0, &["judge", "test", "k2"]);
    // A verdict of the first judge is still given until the second is locked.
    assert_eq!(s.judge_state("k1"), "locked");
    let said = s.exits(0, &["judge", "lock", "k2"]);
    let again = format!("has not been judged again under k2; run hx measure {gain} --goal g1");
    assert!(said.contains(&again), "{said}");
    assert!(
        said.contains("closed without a verdict: 1 series"),
        "{said}"
    );
    assert_eq!(s.judge_state("k1"), "superseded");
    assert_eq!(s.judge_state("k2"), "locked");
    assert!(s.exits(0, &["judge", "show", "k2"]).contains(&again));

    s.exits(0, &["measure", &gain, "--base", "main", "--wait"]);
    assert!(!s
        .exits(0, &["judge", "show", "k2"])
        .contains("judged again"));
    let locks = "SELECT count(DISTINCT judge_lock) || '' FROM verdict";
    assert_eq!(s.text(locks).as_deref(), Some("2"));
    assert!(s.ledger().verify_verdicts_replay().unwrap().is_empty());
}

#[test]
fn the_lock_runs_no_generator_that_a_leg_can_write() {
    let s = Setup::with_pack(|pack| {
        fs::create_dir(pack.join("judge")).unwrap();
        write_exe(
            &pack.join("judge/plant"),
            "#!/bin/sh\necho x > \"$2/case\"\nfor d in \"$PWD/home/ledger\" \"$2\"; do echo x > \"$d/ran\"; done\n",
        );
        let toml = fs::read_to_string(pack.join("pack.toml")).unwrap();
        let toml = toml.replace("[judge]\n", "[judge]\neditable = [\"judge/**\"]\n");
        fs::write(pack.join("pack.toml"), toml).unwrap();
    });
    let planted = "\n[[planted]]\nid = \"made\"\nmade_by = \"judge/plant\"\nexpect = \"worse\"\n";
    let generated = plan(planted).replace("[\"outcome\"]", "[\"outcome\", \"generators\"]");
    let tests: Vec<Value> = hx_bench::judge_suite::SUITE_TESTS
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name, "status": "pass", "detail": "", "metrics": {}}))
        .collect();
    let made = hx_core::MeasurementPlan::parse(&generated).unwrap();
    let pack = hx_core::Pack::load(&s.pack, None).unwrap();
    let report = json!({
        "v": 1, "judge_id": "k1", "goal_id": "g1", "kind": "program", "seed": 1,
        "has_outside_anchor": true, "tests": tests, "failed": [], "not_run": [],
        "all_applicable_passed": true,
        "files": hx_bench::program_suite::judge_files(&pack, Some(&made)).unwrap(),
    });
    tested_before(&s, CHARTER, &generated, &report.to_string());
    let said = s.exits(1, &["judge", "lock", "k1"]);
    assert!(
        said.contains("'judge/plant' matches judge.editable"),
        "{said}"
    );
    assert!(!s.home.join("ledger/ran").exists());
    assert_eq!(s.judge_state("k1"), "tested");
}

/// A lock and its hash, as the program of before this rule wrote them for the toy pack.
const OLD_LOCK: &str = r#"{
  "v": 1,
  "judge": "k1",
  "goal": "g1",
  "version": 1,
  "kind": "program",
  "plan": "2b5e09610eb7b1882cc6a88c4f962af418d4959444ec1a9141f25832b445b133",
  "files": [
    {
      "path": "check",
      "x": true,
      "sha256": "6879f6a2d8c4726d59a64a0fc298bd6c3a46c14d596e86ae8c9c2ad2272cda91"
    },
    {
      "path": "run",
      "x": true,
      "sha256": "fb315e39e560c567f19ded91a7cbbe578001ff37c81520a3707b4e1bfc371f65"
    }
  ],
  "verdict_rule": "verdict_rule_v1",
  "protocol_version": 1,
  "graders": [],
  "audit": {
    "hash": "ba34d8497b09d6f608e60f932f86d325c22183c5d5c8221e177351d20db2eadb",
    "cases": 0,
    "by_source": {},
    "uses_max": 20
  },
  "seed_commitment": "e5e2673aa8ac2a9e2eb71a4f4c2ce0686031f909c06a9ba4c31bfa675d69d24b",
  "report": "79c7047771c1b1b4ca3604d1bc45df4f147cc4bc00924e1010586d94a385415c",
  "exploits": [],
  "blind_spots": [
    "toy_blind (under): Pieces marked blind gain on the official side only."
  ],
  "locked_by": "owner"
}"#;
const OLD_LOCK_HASH: &str = "55cf21e21edfb1aef58f0eeff0c3162ba2c7917c007740bfca6db978fb95e61d";

#[test]
fn an_old_ledger_replays_the_same() {
    let s = Setup::new();
    let gain = s.variant("gain-1.2");
    s.exits(0, &["measure", &gain, "--base", "main", "--wait"]);
    tested_before(&s, CHARTER, &plan(""), "{}");
    {
        let mut l = hx_core::Ledger::open(&s.home).unwrap();
        let lock = l.store_blob(OLD_LOCK.as_bytes()).unwrap();
        let ev = json!({"id": "k1", "goal": "g1", "kind": "program", "state": "locked",
            "version": 1, "lock": lock, "lock_hash": OLD_LOCK_HASH, "audit_uses_max": 20});
        l.append("judge.changed", "owner", ev).unwrap();
    }
    let lock: hx_core::JudgeLock = serde_json::from_str(OLD_LOCK).unwrap();
    assert_eq!(lock.lock_hash().unwrap(), OLD_LOCK_HASH);

    let verdicts = s.ledger().export_verdicts_canonical().unwrap();
    for file in fs::read_dir(s.home.join("ledger")).unwrap().flatten() {
        if file
            .file_name()
            .to_string_lossy()
            .starts_with("view.sqlite")
        {
            fs::remove_file(file.path()).unwrap();
        }
    }
    drop(hx_core::Ledger::open(&s.home).unwrap());
    assert_eq!(s.ledger().export_verdicts_canonical().unwrap(), verdicts);
    assert!(s.ledger().verify_verdicts_replay().unwrap().is_empty());
    let hash = "SELECT lock_hash FROM judge WHERE id = 'k1' AND state = 'locked'";
    assert_eq!(s.text(hash).as_deref(), Some(OLD_LOCK_HASH));

    // It gives no new verdict, and says what to do.
    let said = s.exits(1, &["measure", &gain, "--base", "main", "--wait"]);
    let words = "this judge was locked before packs were tied to it; test and lock it again";
    assert!(said.contains(words), "{said}");
    assert_eq!(s.ledger().export_verdicts_canonical().unwrap(), verdicts);
    let said = s.exits(0, &["judge", "show", "k1"]);
    let next = "record its plan again with hx judge plan g1 <plan.toml>, then adopt, test and lock";
    assert!(said.contains(next), "{said}");
    s.exits(0, &["status"]);
}
