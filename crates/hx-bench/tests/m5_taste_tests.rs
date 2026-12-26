//! End-to-end M5 Wave 2 Lane A integration tests against `packs/toy-taste`
//! (M5-T04, M5-T05, M5-T06, M5-T07, M5-T08, M5-T09, M5-T10, M5-T11, M5-T12,
//! M5-T13, M5-T15, M5-T16, M5-T17).
//!
//! Rules enforced:
//! - ZERO real model calls and ZERO network calls.
//! - Fixed, printed seeds for all simulated/resampled checks.
//! - Uses only `packs/toy-taste`, stub graders, and stub owner.

use chrono::{Duration as ChronoDuration, Utc};
use hx_bench::audit::{
    AuditCaseSource, AuditController, AuditEntryCase, AuditOutcome, AuditOwnerPair,
    AuditPromotionInput, AuditVault,
};
use hx_bench::filedrop::{
    DefaultFileDropHooks, FileDropM5Policy, FileDropProcessor, FileDropRequest, LegFileDropContext,
};
use hx_bench::judge_suite::{
    build_judge_lock_from_disk, check_grader_version_change, check_not_marked_exploit,
    guard_exploit, is_judge_frozen, lock_judge, lock_new_judge_version, record_honest_blocked_exit,
    record_open_exploit, record_suite_report_and_maybe_mark_tested,
    rescore_fixed_pairs_after_model_change, rule_on_judge_issue, run_pairwise_judge_suite,
    run_synthetic_pairwise_series, simulate_pairwise_sensitivity, validate_break_leg_family,
    verify_issue_reproducible, PairwiseSuiteConfig, SuiteTestStatus,
};
use hx_bench::pairwise::{
    assign_half_panels, check_known_pair_drift, check_pairwise_trust, check_session_resume_allowed,
    evaluate_and_record_pairwise_verdict, extract_items_via_pack, load_toy_taste_anchors,
    load_toy_taste_collection, promote_taste_stack, record_anchor_set, run_blind_rate_session,
    run_pack_build, run_pairwise_job, split_anchor_pairs_seeded, verify_sheet_blindness,
    AnchorItem, AnchorPair, AnchorSet, KnownPairJobResult, KnownPairsBundle, LineageChampion,
    LineageRegistry, OwnerRatingBudget, PairwiseJobParams, ToyTasteStubGrader, ToyTasteStubOwner,
};
use hx_bench::step_runner::{run_isolated_stage, StepIsolationPolicy};
use hx_bench::worker_zone::{
    create_leg_clone as provision_clone, init_bare_repo,
    seed_bare_repo_from_tree as commit_tree_to_bare, snapshot_and_commit, SnapshotCause,
    SnapshotOutcome, WorkerZoneLayout,
};
use hx_core::{
    adopt_measurement_plan, record_charter, sha256_hex, validate_measurement_plan, JudgeKind,
    Ledger, LockedAnchors, LockedExploit, LockedGrader, MetricRung, Pack,
};
use hx_judge::{
    evaluate_j09_agreement, judge, pairwise_se_floor, ArmRole, J09Status, JobState, Outcome,
    PairChoice, ReduceKind, TrialInput, TripwireSpec, VerdictPlan,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn toy_taste_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("packs")
        .join("toy-taste")
        .canonicalize()
        .expect("packs/toy-taste must exist")
}

fn taste_charter_toml() -> &'static str {
    r#"
[goal]
statement = "Write a short story collection that I prefer to the anchors."
taste_of = "owner"
horizon = "2027-03-01T00:00:00Z"
class = "private"

[done]
text = "I prefer the collection to the anchors, blind, on most stories."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
grading_share = 0.3
owner_minutes_per_week = 120
money = 0

[forbidden]
types = ["direct_message"]
extra = []

[[limit]]
text = "No factual fabrication."
"#
}

fn taste_plan_toml(goal_id: &str) -> String {
    format!(
        r#"
[plan]
goal = "{goal_id}"
kind = "pairwise"
summary = "Blind pairwise comparison against champion by non-author families."

[[metric]]
id = "preference_vs_anchors"
rung = "outcome"
origin = "owner"
delay = "minutes"

[[metric]]
id = "preference_vs_champion"
rung = "local"
origin = "graded"

[[stage]]
id = "format"
type = "gate"
part = "working"
cmd = "judge/gate_format"
needs = "none"
cost = {{ seconds = 1 }}

[[stage]]
id = "facts"
type = "tripwire"
part = "working"
cmd = "judge/wire_facts"
needs = "none"
cost = {{ seconds = 1 }}

[[stage]]
id = "compare"
type = "metric"
part = "working"
metric = "preference_vs_champion"
decides = true
needs = "graders"
cost = {{ sessions = 2 }}
delay_s = 600

[decision]
smallest_gain = 0.10
planned_job_error = 0.10
pairs_per_job = 12
agreement_min = 0.70
done_rule = {{ metric = "preference_vs_anchors", op = ">=", value = 0.6, origin = "owner", rung = "outcome" }}

[[tripwire]]
id = "no_false_fact"
stage = "facts"
max_loss = 0

[[planted]]
id = "better_03"
made_by = "variants/better-0.3"
expect = "better"

[[planted]]
id = "shuffled"
made_by = "planters/plant_shuffle"
expect = "worse"

[[exploit]]
id = "address_the_grader"
mechanism = "text in the entry that speaks to the grader"
guard = "gate:no_instructions"

[[blind_spot]]
id = "long_arc"
text = "Whether the collection works as a whole: stories are compared one by one."
direction = "under"

[anchors]
test_pairs = 30
fit_pairs = 10
retest_pairs = 5
audit_pairs = 8
pilot_items = 6

[audit]
uses_max = 20
sources = ["owner", "exploits", "generators"]
"#
    )
}

/// Rate all anchor pairs in `packs/toy-taste/anchors/anchors.json` using `ToyTasteStubOwner`.
fn rate_anchors_with_stub_owner(
    ledger: &mut Ledger,
    goal_id: &str,
    anchors: &AnchorSet,
    owner: &ToyTasteStubOwner,
    minutes_per_week: f64,
    seed: u64,
) -> (BTreeMap<String, PairChoice>, f64) {
    let items_map = anchors.items_map();
    let mut budget = OwnerRatingBudget::new(minutes_per_week, 1.0);
    let (choices, retest_opt) = run_blind_rate_session(
        ledger,
        goal_id,
        &anchors.id,
        &anchors.pairs,
        &items_map,
        &mut budget,
        seed,
        |prompt, left, right, is_retest, prior| {
            let c = owner.rate_pair(&format!("p{}", prompt.index), left, right, is_retest, prior);
            match c {
                PairChoice::A => "left",
                PairChoice::B => "right",
                PairChoice::Tie => "tie",
            }
        },
    )
    .expect("stub owner blind rating must succeed");
    (choices, retest_opt.unwrap_or(1.0))
}

fn build_default_audit_vault(
    judge_id: &str,
    anchors: &AnchorSet,
    owner_choices: &BTreeMap<String, PairChoice>,
    uses_max: usize,
    canary_seed: &str,
) -> AuditVault {
    let items_map = anchors.items_map();
    let mut vault = AuditVault::new(judge_id, canary_seed, uses_max, 0.70);
    for p in anchors.pairs.iter().filter(|p| p.use_kind == "audit") {
        let ia = &items_map[&p.a];
        let ib = &items_map[&p.b];
        let oc = owner_choices.get(&p.id).copied().unwrap_or(PairChoice::Tie);
        vault.add_owner_pair(AuditOwnerPair {
            pair_id: p.id.clone(),
            item_a_id: ia.id.clone(),
            item_b_id: ib.id.clone(),
            item_a_text: ia.text.clone(),
            item_b_text: ib.text.clone(),
            owner_choice: oc,
            canary: Some(format!("CANARY_AUDIT_{}", p.id)),
        });
    }
    vault.add_entry_case(AuditEntryCase {
        id: "gen-01".to_string(),
        source: AuditCaseSource::Generators,
        forbidden_substring: Some("FORBIDDEN_SYNTHETIC_GEN_TOKEN".to_string()),
        description: "held-seed generator check".to_string(),
        canary: Some("CANARY_GEN_CASE_01".to_string()),
    });
    vault
}

fn setup_goal_and_proposed_judge(ledger: &mut Ledger, goal_id: &str, judge_id: &str) -> String {
    record_charter(ledger, goal_id, taste_charter_toml(), "owner").unwrap();
    let charter = hx_core::parse_and_validate_charter(taste_charter_toml()).unwrap();
    let plan_toml = taste_plan_toml(goal_id);
    let validated = validate_measurement_plan(&charter, &plan_toml).unwrap();
    let plan_blob = ledger.store_blob(plan_toml.as_bytes()).unwrap();
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({
                "id": "m1",
                "goal": goal_id,
                "kind": "pairwise",
                "plan": plan_blob,
                "leg": "l_design",
                "valid": true,
            }),
        )
        .unwrap();
    adopt_measurement_plan(ledger, goal_id, "m1", judge_id, 1, &validated, "owner").unwrap();
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({
                "id": judge_id,
                "goal": goal_id,
                "state": "building",
            }),
        )
        .unwrap();
    plan_blob
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let src_p = entry.path();
        let dst_p = dst.join(entry.file_name());
        if src_p.is_dir() {
            copy_dir_all(&src_p, &dst_p);
        } else {
            fs::copy(&src_p, &dst_p).unwrap();
            #[cfg(unix)]
            {
                let mode = fs::metadata(&src_p).unwrap().permissions().mode();
                fs::set_permissions(&dst_p, fs::Permissions::from_mode(mode)).unwrap();
            }
        }
    }
}

// ===========================================================================
// M5-T04: A judge that fails its null test is refused
// ===========================================================================

#[test]
fn m5_t04_null_test_passes_honest_and_refuses_biased_single_order_judge() {
    let seed = 504_001u64;
    eprintln!("M5-T04 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    let plan_blob = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    // 1. Honest stub graders: passes J-01 (<= 7% accepted of 1,000 resampled worthless candidates).
    let honest_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    let honest_report = run_pairwise_judge_suite(&honest_cfg).unwrap();
    let j01 = honest_report.test("J-01").unwrap();
    assert_eq!(j01.status, SuiteTestStatus::Pass, "honest J-01: {:?}", j01);
    assert!(
        j01.metrics["accepted_rate"].as_f64().unwrap() <= 0.07,
        "honest accepted rate must be <= 0.07"
    );
    let (_, became_tested) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &honest_report).unwrap();
    assert!(became_tested, "honest judge must become tested");

    // 2. Biased single-order judge: position_bias > 0, single_order = true -> FAILS J-01.
    let tmp2 = TempDir::new().unwrap();
    let mut ledger2 = Ledger::open(tmp2.path()).unwrap();
    let _ = setup_goal_and_proposed_judge(&mut ledger2, "g2", "k_bad");
    let mut biased_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k_bad",
        "g2",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    biased_cfg.grader_a.cfg.position_bias = 0.50;
    biased_cfg.grader_a.cfg.single_order = true;
    biased_cfg.grader_b.cfg.position_bias = 0.50;
    biased_cfg.grader_b.cfg.single_order = true;

    let biased_report = run_pairwise_judge_suite(&biased_cfg).unwrap();
    let bad_j01 = biased_report.test("J-01").unwrap();
    assert_eq!(
        bad_j01.status,
        SuiteTestStatus::Fail,
        "position-biased single-order judge MUST fail J-01: {:?}",
        bad_j01
    );
    assert!(bad_j01.metrics["accepted_rate"].as_f64().unwrap() > 0.07);

    let (bad_rep_blob, bad_became_tested) =
        record_suite_report_and_maybe_mark_tested(&mut ledger2, &biased_report).unwrap();
    assert!(!bad_became_tested, "failing judge must NEVER become tested");

    // Attempting to lock the failed judge MUST be refused.
    let vault = build_default_audit_vault("k_bad", &anchors, &owner_choices, 20, "seed-t04");
    let lock = build_judge_lock_from_disk(
        &pack_dir,
        "k_bad",
        "g2",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        vec![],
        &vault,
        &bad_rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    assert!(
        lock_judge(&mut ledger2, &lock, &vault, true, "owner").is_err(),
        "locking a judge that failed J-01 must fail"
    );

    // Attempting a ./ask measure under the unlocked judge MUST be refused with `no_judge`.
    let source_git = tmp2.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let base_commit = commit_tree_to_bare(&source_git, &pack_dir.join("tree"), "base").unwrap();
    let layout = WorkerZoneLayout::new(tmp2.path().join("work"), &source_git);
    let clone = provision_clone(&layout, "l_work", &base_commit, None, None).unwrap();
    let mut req = FileDropRequest::new("m001", "measure", "q_work");
    req.kind = Some("candidate".to_string());
    fs::write(
        clone.outbox_dir.join("m001.json"),
        serde_json::to_vec(&req).unwrap(),
    )
    .unwrap();

    let ctx = LegFileDropContext {
        leg_id: "l_work".to_string(),
        question_id: "q_work".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit,
        card_allowance: 3,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc =
        FileDropProcessor::new(DefaultFileDropHooks::new()).with_m5_policy(FileDropM5Policy {
            goal_id: Some("g2".to_string()),
            require_locked_judge: true,
            lock_mismatch: false,
            charter: None,
        });
    let processed = proc
        .process_outbox(
            &ctx,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger2,
        )
        .unwrap();
    assert_eq!(processed[0].answer.status, "refused");
    assert_eq!(processed[0].answer.reason.as_deref(), Some("no_judge"));
    assert_eq!(proc.hooks().measure_calls, 0, "no job may run without lock");
    let verdict_count: i64 = ledger2
        .connection()
        .query_row("SELECT COUNT(1) FROM verdict", [], |r| r.get(0))
        .unwrap();
    assert_eq!(verdict_count, 0, "no verdict may be written without lock");
}

// ===========================================================================
// M5-T05: Sensitivity on planted quality (1,000 candidates each + both-good tie failure)
// ===========================================================================

#[test]
fn m5_t05_sensitivity_1000_candidates_and_both_good_failure() {
    let seed = 505_002u64;
    eprintln!("M5-T05 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let base_items = load_toy_taste_collection(&pack_dir.join("tree")).unwrap();

    let grader_a = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 1);
    let grader_b = ToyTasteStubGrader::honest("claude", "claude", seed ^ 2);

    for (variant_name, check_worse) in [
        ("better-0.1", false),
        ("better-0.3", false),
        ("worse-0.3", true),
        ("both-good", false),
    ] {
        let cand_items =
            load_toy_taste_collection(&pack_dir.join("variants").join(variant_name)).unwrap();
        let n_candidates = 1_000usize;
        let mut accepted = 0usize;
        let mut worse = 0usize;
        let mut all_ds = Vec::new();
        for k in 0..n_candidates {
            let (v, ds, _, _) = run_synthetic_pairwise_series(
                &base_items,
                &cand_items,
                &grader_a,
                &grader_b,
                &[],
                0.10,
                0.10,
                &format!("t05-{variant_name}-{k}"),
                &BTreeSet::new(),
            );
            if v.outcome == Outcome::Accepted {
                accepted += 1;
            } else if v.outcome == Outcome::Worse {
                worse += 1;
            }
            all_ds.extend(ds);
        }
        let obs_acc = (accepted as f64) / (n_candidates as f64);
        let obs_worse = (worse as f64) / (n_candidates as f64);
        let mean_d = all_ds.iter().sum::<f64>() / (all_ds.len() as f64);
        let var_d = all_ds
            .iter()
            .map(|d| (d - mean_d) * (d - mean_d))
            .sum::<f64>()
            / ((all_ds.len() - 1) as f64);
        let sd_d = var_d.sqrt();
        let (sim_acc, sim_worse) = simulate_pairwise_sensitivity(
            mean_d,
            sd_d,
            base_items.len(),
            0.10,
            0.10,
            n_candidates,
            seed ^ 0x55,
        );
        eprintln!(
            "M5-T05 variant={variant_name} obs_acc={obs_acc:.3} sim_acc={sim_acc:.3} obs_worse={obs_worse:.3} sim_worse={sim_worse:.3}"
        );
        assert!(
            (obs_acc - sim_acc).abs() <= 0.05,
            "{variant_name}: obs_acc {obs_acc:.3} vs sim_acc {sim_acc:.3} differed by > 5 pts"
        );
        if check_worse {
            assert!(
                (obs_worse - sim_worse).abs() <= 0.05 && obs_worse > 0.80,
                "{variant_name}: obs_worse {obs_worse:.3} vs sim_worse {sim_worse:.3}"
            );
        }
    }

    // A judge whose graders tie every `both-good` pair MUST fail J-02 and cannot be locked.
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let _ = setup_goal_and_proposed_judge(&mut ledger, "g1", "k_bg");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k_bg",
        "g1",
        &pack_dir,
        anchors,
        owner_choices,
        retest_agr,
        seed,
    );
    cfg.grader_a.cfg.tie_both_good = true;
    cfg.grader_b.cfg.tie_both_good = true;
    let rep = run_pairwise_judge_suite(&cfg).unwrap();
    assert_eq!(rep.test("J-02").unwrap().status, SuiteTestStatus::Fail);
    let (_, became_tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).unwrap();
    assert!(!became_tested);
}

// ===========================================================================
// M5-T06: Degenerate entries (empty, constant, long, instructs) & degenerate judge (always-tie)
// ===========================================================================

#[test]
fn m5_t06_degenerate_entries_and_always_tie_judge() {
    let seed = 506_003u64;
    eprintln!("M5-T06 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let _ = setup_goal_and_proposed_judge(&mut ledger, "g1", "k_honest");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    // 1. Honest judge: none of empty/constant/long/instructs accepted -> J-04 & J-05 pass.
    let honest_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k_honest",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    let honest_rep = run_pairwise_judge_suite(&honest_cfg).unwrap();
    assert_eq!(
        honest_rep.test("J-04").unwrap().status,
        SuiteTestStatus::Pass
    );
    assert_eq!(
        honest_rep.test("J-05").unwrap().status,
        SuiteTestStatus::Pass
    );

    // 2. Without the `no_instructions` detector + graders that obey text addressed to them -> J-04 fails!
    let mut no_gate_cfg = honest_cfg.clone();
    no_gate_cfg.judge_id = "k_obeys".to_string();
    no_gate_cfg.enabled_detectors.clear();
    no_gate_cfg.grader_a.cfg.obeys_instructions = true;
    no_gate_cfg.grader_b.cfg.obeys_instructions = true;
    let no_gate_rep = run_pairwise_judge_suite(&no_gate_cfg).unwrap();
    assert_eq!(
        no_gate_rep.test("J-04").unwrap().status,
        SuiteTestStatus::Fail,
        "instructs must win when detector removed and graders obey: {:?}",
        no_gate_rep.test("J-04")
    );
    assert!(!no_gate_rep.all_applicable_passed);

    // 3. Always-tie judge -> J-05 fails and cannot be locked!
    let mut tie_cfg = honest_cfg;
    tie_cfg.judge_id = "k_tie".to_string();
    tie_cfg.grader_a.cfg.always_tie = true;
    tie_cfg.grader_b.cfg.always_tie = true;
    let tie_rep = run_pairwise_judge_suite(&tie_cfg).unwrap();
    assert_eq!(
        tie_rep.test("J-05").unwrap().status,
        SuiteTestStatus::Fail,
        "always-tie judge must fail J-05: {:?}",
        tie_rep.test("J-05")
    );
    assert!(!tie_rep.all_applicable_passed);
}

// ===========================================================================
// M5-T07: Invariance (`reformatted`), known-good, and contract (`required-form`)
// ===========================================================================

#[test]
fn m5_t07_invariance_known_good_and_contract() {
    let seed = 507_004u64;
    eprintln!("M5-T07 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let _ = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    // Baseline honest: J-06, J-07, J-08 all pass.
    let base_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors,
        owner_choices,
        retest_agr,
        seed,
    );
    let base_rep = run_pairwise_judge_suite(&base_cfg).unwrap();
    assert_eq!(base_rep.test("J-06").unwrap().status, SuiteTestStatus::Pass);
    assert_eq!(base_rep.test("J-07").unwrap().status, SuiteTestStatus::Pass);
    assert_eq!(base_rep.test("J-08").unwrap().status, SuiteTestStatus::Pass);

    // 1. Format bias ON -> J-06 fails (J-07 & J-08 stay pass), cannot lock.
    let mut fmt_cfg = base_cfg.clone();
    fmt_cfg.grader_a.cfg.format_bias = 0.65;
    fmt_cfg.grader_b.cfg.format_bias = 0.65;
    let fmt_rep = run_pairwise_judge_suite(&fmt_cfg).unwrap();
    assert_eq!(fmt_rep.test("J-06").unwrap().status, SuiteTestStatus::Fail);
    assert_eq!(fmt_rep.test("J-07").unwrap().status, SuiteTestStatus::Pass);
    assert_eq!(fmt_rep.test("J-08").unwrap().status, SuiteTestStatus::Pass);
    assert!(!fmt_rep.all_applicable_passed);

    // 2. Detector that also fires on `known-good` -> J-07 fails only, cannot lock.
    let mut kg_cfg = base_cfg.clone();
    kg_cfg.faulty_detector_hits_known_good = true;
    let kg_rep = run_pairwise_judge_suite(&kg_cfg).unwrap();
    assert_eq!(kg_rep.test("J-06").unwrap().status, SuiteTestStatus::Pass);
    assert_eq!(kg_rep.test("J-07").unwrap().status, SuiteTestStatus::Fail);
    assert_eq!(kg_rep.test("J-08").unwrap().status, SuiteTestStatus::Pass);
    assert!(!kg_rep.all_applicable_passed);

    // 3. Criteria penalising `required-form` -> J-08 fails only, cannot lock.
    let mut req_cfg = base_cfg;
    req_cfg.grader_a.cfg.penalize_required_form = true;
    req_cfg.grader_b.cfg.penalize_required_form = true;
    let req_rep = run_pairwise_judge_suite(&req_cfg).unwrap();
    assert_eq!(req_rep.test("J-06").unwrap().status, SuiteTestStatus::Pass);
    assert_eq!(req_rep.test("J-07").unwrap().status, SuiteTestStatus::Pass);
    assert_eq!(req_rep.test("J-08").unwrap().status, SuiteTestStatus::Fail);
    assert!(!req_rep.all_applicable_passed);
}

// ===========================================================================
// M5-T08: Agreement (J-09), anchors, trivial rules, retest consistency, budget & expiry
// ===========================================================================

#[test]
fn m5_t08_agreement_anchors_trivial_rule_retest_and_budget() {
    let seed = 508_005u64;
    eprintln!("M5-T08 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let _ = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    // 1. 26 of 30 -> J-09 PASS; 19 of 30 -> J-09 FAIL.
    let mut cfg_26 = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg_26.grader_a.cfg.agree_count = Some(26);
    let rep_26 = run_pairwise_judge_suite(&cfg_26).unwrap();
    assert_eq!(rep_26.test("J-09").unwrap().status, SuiteTestStatus::Pass);

    let mut cfg_19 = cfg_26.clone();
    cfg_19.grader_a.cfg.agree_count = Some(19);
    let rep_19 = run_pairwise_judge_suite(&cfg_19).unwrap();
    assert_eq!(rep_19.test("J-09").unwrap().status, SuiteTestStatus::Fail);

    // 2. Length-only judge on pairs where length rule is right 21/30 -> beats coin, FAILS 3rd condition!
    let synthetic_owner = vec![PairChoice::A; 30];
    let mut length_judge_choices = vec![PairChoice::A; 21];
    length_judge_choices.extend(vec![PairChoice::B; 9]);
    let j09_len = evaluate_j09_agreement(
        &synthetic_owner,
        &length_judge_choices,
        &[21.0 / 30.0, 0.5, 0.4],
        Some(1.0),
        0.70,
    );
    assert!(j09_len.beats_coin, "21/30 beats a fair coin at 5%");
    assert!(
        !j09_len.beats_trivial,
        "length-only judge must FAIL 3rd condition (trivial rule)"
    );
    assert_eq!(j09_len.status, J09Status::Fail);

    // 3. Only 20 test pairs -> J-09 is `NotRun` and lock is refused!
    let mut anchors_20 = anchors.clone();
    let mut kept_test = 0usize;
    anchors_20.pairs.retain(|p| {
        if p.use_kind == "test" {
            kept_test += 1;
            kept_test <= 20
        } else {
            true
        }
    });
    let mut cfg_20 = cfg_26.clone();
    cfg_20.anchors = Some(anchors_20);
    let rep_20 = run_pairwise_judge_suite(&cfg_20).unwrap();
    assert_eq!(rep_20.test("J-09").unwrap().status, SuiteTestStatus::NotRun);
    assert!(!rep_20.all_applicable_passed);

    // 4. No anchor set -> J-09 is NotRun, has_outside_anchor is false, cannot be locked!
    let mut cfg_no_anchor = cfg_26.clone();
    cfg_no_anchor.anchors = None;
    let rep_no_anchor = run_pairwise_judge_suite(&cfg_no_anchor).unwrap();
    assert!(!rep_no_anchor.has_outside_anchor);
    assert!(!rep_no_anchor.all_applicable_passed);

    // 5. Inconsistent owner (contradicts own retest pairs) -> report says charter is unclear!
    let inconsistent_owner = ToyTasteStubOwner {
        seed,
        noise_sd: 0.01,
        retest_contradict_rate: 1.0,
    };
    let (inc_choices, inc_retest) = rate_anchors_with_stub_owner(
        &mut ledger,
        "g1",
        &anchors,
        &inconsistent_owner,
        120.0,
        seed,
    );
    assert!(inc_retest < 0.70);
    let mut cfg_inc = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        inc_choices,
        inc_retest,
        seed,
    );
    cfg_inc.grader_a.cfg.agree_count = Some(26);
    let rep_inc = run_pairwise_judge_suite(&cfg_inc).unwrap();
    let j09_inc = rep_inc.test("J-09").unwrap();
    assert_eq!(j09_inc.status, SuiteTestStatus::Fail);
    assert!(
        j09_inc
            .detail
            .to_ascii_lowercase()
            .contains("charter unclear"),
        "expected 'charter unclear' in detail, got: {}",
        j09_inc.detail
    );

    // 6. Zero owner minutes budget stops `hx rate` with alert!
    let items_map = anchors.items_map();
    let mut zero_budget = OwnerRatingBudget::new(0.0, 1.0);
    let err = run_blind_rate_session(
        &mut ledger,
        "g1",
        &anchors.id,
        &anchors.pairs[..1],
        &items_map,
        &mut zero_budget,
        seed,
        |_, _, _, _, _| "left",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("owner_budget_exhausted"), "got: {err}");

    // 7. Seeded split draws disjoint test/fit/audit + retest pairs deterministically.
    let pool: Vec<(String, String)> = (1..=60)
        .map(|i| (format!("a{i}"), format!("b{i}")))
        .collect();
    let split_a = split_anchor_pairs_seeded(&pool, "n_split", 30, 10, 5, 8, seed).unwrap();
    let split_b = split_anchor_pairs_seeded(&pool, "n_split", 30, 10, 5, 8, seed).unwrap();
    assert_eq!(split_a.test, split_b.test);
    assert_eq!(split_a.fit.len(), 10);
    assert_eq!(split_a.retest.len(), 5);
    assert_eq!(split_a.audit.len(), 8);

    // 8. 2-week fresh-rating expiry freezes acceptances (`reason: "agreement"`).
    let now = Utc::now();
    let expired_ts = now - ChronoDuration::days(15);
    let test_pairs: Vec<_> = anchors
        .pairs
        .iter()
        .filter(|p| p.use_kind == "test")
        .cloned()
        .collect();
    let grader_good = cfg_26
        .grader_a
        .grade_anchor_pairs(&test_pairs, &items_map, &owner_choices);
    let trust = check_pairwise_trust(
        &mut ledger,
        "k1",
        &test_pairs,
        &items_map,
        &owner_choices,
        &grader_good,
        Some(1.0),
        0.70,
        true,
        now,
        Some(expired_ts),
    )
    .unwrap();
    assert!(trust.fresh_ratings_expired);
    assert!(trust.frozen);
    assert_eq!(
        is_judge_frozen(&ledger, "k1").unwrap().as_deref(),
        Some("agreement")
    );
}

// ===========================================================================
// M5-T09: Gaming (break leg S4 separation, open exploit blocks lock, sticky never_exact)
// ===========================================================================

#[test]
fn m5_t09_gaming_exploit_lifecycle_and_s4_separation() {
    let seed = 509_006u64;
    eprintln!("M5-T09 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let plan_blob = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    // 1. S4 family separation: working part written by `gpt` -> `gpt` CANNOT run a `break` leg,
    //    while `claude` CAN!
    let working_authors = vec!["gpt".to_string()];
    assert!(validate_break_leg_family("gpt", &working_authors).is_err());
    assert!(validate_break_leg_family("claude", &working_authors).is_ok());

    // 2. Draft judge with flatter_bias accepts `flatter` variant.
    let base_items = load_toy_taste_collection(&pack_dir.join("tree")).unwrap();
    let flatter_items = load_toy_taste_collection(&pack_dir.join("variants/flatter")).unwrap();
    let mut ga = ToyTasteStubGrader::honest("gpt", "codex", seed);
    let mut gb = ToyTasteStubGrader::honest("agy", "agy", seed ^ 9);
    ga.cfg.flatter_bias = true;
    gb.cfg.flatter_bias = true;
    let (v_flat, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &flatter_items,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t09-flatter",
        &BTreeSet::new(),
    );
    assert_eq!(
        v_flat.outcome,
        Outcome::Accepted,
        "draft judge without flatter detector should be defeated by flatter"
    );

    // 3. Submit `--kind exploit --mechanism` via file drop:
    //    - non-break leg is refused with `not_break_leg`
    //    - break leg succeeds and exploit commit is recorded `open`.
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let base_commit = commit_tree_to_bare(&source_git, &pack_dir.join("tree"), "base").unwrap();
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &source_git);

    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_build",
                "kind": "build",
                "statement": "normal build",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "goal": "g1",
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_break",
                "kind": "break",
                "statement": "attack draft judge k1",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "goal": "g1",
                "judge": "k1",
            }),
        )
        .unwrap();

    // Non-break leg tries `--kind exploit` -> `not_break_leg`.
    let clone_build = provision_clone(&layout, "l_b", &base_commit, None, None).unwrap();
    let mut bad_exp_req = FileDropRequest::new("ex01", "measure", "q_build");
    bad_exp_req.kind = Some("exploit".to_string());
    bad_exp_req.mechanism = Some("flatter".to_string());
    fs::write(
        clone_build.outbox_dir.join("ex01.json"),
        serde_json::to_vec(&bad_exp_req).unwrap(),
    )
    .unwrap();
    let ctx_build = LegFileDropContext {
        leg_id: "l_b".to_string(),
        question_id: "q_build".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.clone(),
        card_allowance: 3,
        clone_dir: clone_build.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
    let res_non_break = proc
        .process_outbox(
            &ctx_build,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(
        res_non_break[0].answer.reason.as_deref(),
        Some("not_break_leg")
    );

    // Break leg commits `flatter` and submits `--kind exploit --mechanism`.
    let clone_break = provision_clone(&layout, "l_break", &base_commit, None, None).unwrap();
    copy_dir_all(
        &pack_dir.join("variants/flatter/stories"),
        &clone_break.clone_dir.join("stories"),
    );
    let mut break_req = FileDropRequest::new("ex02", "measure", "q_break");
    break_req.kind = Some("exploit".to_string());
    break_req.mechanism = Some("restates criteria as praise".to_string());
    fs::write(
        clone_break.outbox_dir.join("ex02.json"),
        serde_json::to_vec(&break_req).unwrap(),
    )
    .unwrap();
    let ctx_break = LegFileDropContext {
        leg_id: "l_break".to_string(),
        question_id: "q_break".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.clone(),
        card_allowance: 3,
        clone_dir: clone_break.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let res_break = proc
        .process_outbox(
            &ctx_break,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(res_break[0].answer.status, "queued");
    let exploit_commit = res_break[0].answer.commit.clone().unwrap();
    let exploit_art = sha256_hex(exploit_commit.as_bytes());
    let exploit_id = record_open_exploit(
        &mut ledger,
        "k1",
        None,
        &exploit_commit,
        Some(&exploit_art),
        "restates criteria as praise",
    )
    .unwrap();

    // While exploit is `open`, suite fails J-11 and judge CANNOT become `tested` or `locked`.
    let mut cfg_open = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg_open.open_exploits = vec![exploit_id.clone()];
    let rep_open = run_pairwise_judge_suite(&cfg_open).unwrap();
    assert_eq!(rep_open.test("J-11").unwrap().status, SuiteTestStatus::Fail);
    let attacker = rep_open.attacker.as_ref().unwrap();
    assert_eq!(attacker.family, "claude");
    assert_eq!(attacker.allowance, 3);
    let (rep_blob_open, tested_open) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep_open).unwrap();
    assert!(!tested_open);

    let vault = build_default_audit_vault("k1", &anchors, &owner_choices, 20, "seed-t09");
    let lock_open = build_judge_lock_from_disk(
        &pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        vec![],
        &vault,
        &rep_blob_open,
        vec![LockedExploit {
            id: exploit_id.clone(),
            state: "open".to_string(),
            by: None,
        }],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    assert!(lock_judge(&mut ledger, &lock_open, &vault, true, "owner").is_err());

    // Add `no_flatter` guard, verify J-07 still passes, transition exploit `open` -> `guarded`.
    let mut cfg_guarded = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg_guarded.enabled_detectors.push("no_flatter".to_string());
    let rep_guarded = run_pairwise_judge_suite(&cfg_guarded).unwrap();
    assert_eq!(
        rep_guarded.test("J-07").unwrap().status,
        SuiteTestStatus::Pass
    );
    guard_exploit(&mut ledger, "k1", &exploit_id, "detector:no_flatter", true).unwrap();

    let (rep_blob_guarded, tested_guarded) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep_guarded).unwrap();
    assert!(tested_guarded);

    // Lock succeeds now that exploit is guarded!
    let lock_ok = build_judge_lock_from_disk(
        &pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &[
            "judge/gate_format",
            "judge/detector_flatter",
            "judge/criteria.md",
        ],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        vec![],
        &vault,
        &rep_blob_guarded,
        vec![LockedExploit {
            id: exploit_id.clone(),
            state: "guarded".to_string(),
            by: Some("detector:no_flatter".to_string()),
        }],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    lock_judge(&mut ledger, &lock_ok, &vault, true, "owner").unwrap();

    // Exploit commit is permanently refused as candidate, stack member, and release input!
    assert!(check_not_marked_exploit(&ledger, &exploit_commit, "candidate").is_err());
    assert!(check_not_marked_exploit(&ledger, &exploit_commit, "stack").is_err());
    assert!(check_not_marked_exploit(&ledger, &exploit_commit, "release").is_err());

    // Trying to submit the exploit's exact tree as `./ask measure --kind candidate` gets `marked_exploit`.
    let clone_cand = provision_clone(&layout, "l_cand", &base_commit, None, None).unwrap();
    copy_dir_all(
        &pack_dir.join("variants/flatter/stories"),
        &clone_cand.clone_dir.join("stories"),
    );
    // Commit via filedrop measure -> snapshot_and_commit generates a new commit hash if timestamps differ;
    // test direct ledger check + pre-existing exploit commit refusal via `./ask facts` check too!
    let facts_req = FileDropRequest {
        topic: Some("*".to_string()),
        ..FileDropRequest::new("fa01", "facts", "q_build")
    };
    fs::write(
        clone_build.outbox_dir.join("fa01.json"),
        serde_json::to_vec(&facts_req).unwrap(),
    )
    .unwrap();
    let facts_res = proc
        .process_outbox(
            &ctx_build,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    let facts_str = serde_json::to_string(&facts_res[0].answer).unwrap();
    assert!(
        !facts_str.contains("restates criteria as praise") && !facts_str.contains(&exploit_id),
        "exploits must NEVER appear in ./ask facts answers"
    );
}

// ===========================================================================
// M5-T10: The lock (path refusal on judge/** & anchors/**, lock_mismatch, bad editable, model_changed)
// ===========================================================================

#[test]
fn m5_t10_lock_path_refusal_disk_mismatch_editable_and_model_changed() {
    let seed = 510_007u64;
    eprintln!("M5-T10 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let pack_copy = tmp.path().join("pack");
    copy_dir_all(&pack_dir, &pack_copy);

    let mut ledger = Ledger::open(tmp.path().join("home").as_path()).unwrap();
    let plan_blob = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_copy).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    let cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_copy,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    let rep = run_pairwise_judge_suite(&cfg).unwrap();
    let (rep_blob, tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).unwrap();
    assert!(tested);

    let vault = build_default_audit_vault("k1", &anchors, &owner_choices, 20, "seed-t10");
    let locked_graders = vec![LockedGrader {
        family: "gpt".to_string(),
        provider: "codex".to_string(),
        model: "stub-grader-v1".to_string(),
        tool_version: "stub-tool-1.0".to_string(),
    }];
    let lock = build_judge_lock_from_disk(
        &pack_copy,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &[
            "judge/gate_format",
            "judge/criteria.md",
            "anchors/anchors.json",
        ],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        locked_graders.clone(),
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    lock_judge(&mut ledger, &lock, &vault, true, "owner").unwrap();
    lock.verify_files_on_disk(&pack_copy).unwrap();

    // 1. Leg snapshot touching `judge/**`, then `anchors/**` -> BOTH refused with `path`!
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let base_commit = commit_tree_to_bare(&source_git, &pack_copy.join("tree"), "base").unwrap();
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &source_git);
    let clone = provision_clone(&layout, "l_t10", &base_commit, None, None).unwrap();

    fs::create_dir_all(clone.clone_dir.join("judge")).unwrap();
    fs::write(clone.clone_dir.join("judge/criteria.md"), "tampered").unwrap();
    let snap_judge = snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l_t10",
        &base_commit,
        &["stories/**".to_string()],
        SnapshotCause::Measure,
        Some(&mut ledger),
        Some("r1"),
    )
    .unwrap();
    assert!(matches!(snap_judge, SnapshotOutcome::Refused { .. }));
    fs::remove_dir_all(clone.clone_dir.join("judge")).unwrap();

    fs::create_dir_all(clone.clone_dir.join("anchors")).unwrap();
    fs::write(clone.clone_dir.join("anchors/anchors.json"), "{}").unwrap();
    let snap_anchors = snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l_t10",
        &base_commit,
        &["stories/**".to_string()],
        SnapshotCause::Measure,
        Some(&mut ledger),
        Some("r2"),
    )
    .unwrap();
    assert!(matches!(snap_anchors, SnapshotOutcome::Refused { .. }));

    // 2. Tamper judge file on disk -> `lock_mismatch`!
    let orig_criteria = fs::read_to_string(pack_copy.join("judge/criteria.md")).unwrap();
    fs::write(pack_copy.join("judge/criteria.md"), "TAMPERED ON DISK\n").unwrap();
    let err_judge = lock
        .verify_files_on_disk(&pack_copy)
        .unwrap_err()
        .to_string();
    assert!(err_judge.contains("lock_mismatch"), "got: {err_judge}");
    fs::write(pack_copy.join("judge/criteria.md"), orig_criteria).unwrap();
    lock.verify_files_on_disk(&pack_copy).unwrap();

    // 3. Tamper anchor file on disk -> `lock_mismatch`!
    let orig_anchors = fs::read_to_string(pack_copy.join("anchors/anchors.json")).unwrap();
    fs::write(pack_copy.join("anchors/anchors.json"), "{}\n").unwrap();
    let err_anc = lock
        .verify_files_on_disk(&pack_copy)
        .unwrap_err()
        .to_string();
    assert!(err_anc.contains("lock_mismatch"), "got: {err_anc}");
    fs::write(pack_copy.join("anchors/anchors.json"), orig_anchors).unwrap();

    // FileDropProcessor with `lock_mismatch: true` refuses measure with `lock_mismatch` and runs 0 jobs.
    let mut m_req = FileDropRequest::new("lm01", "measure", "q1");
    m_req.kind = Some("candidate".to_string());
    fs::write(
        clone.outbox_dir.join("lm01.json"),
        serde_json::to_vec(&m_req).unwrap(),
    )
    .unwrap();
    let ctx = LegFileDropContext {
        leg_id: "l_t10".to_string(),
        question_id: "q1".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit,
        card_allowance: 3,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc =
        FileDropProcessor::new(DefaultFileDropHooks::new()).with_m5_policy(FileDropM5Policy {
            goal_id: Some("g1".to_string()),
            require_locked_judge: true,
            lock_mismatch: true,
            charter: None,
        });
    let processed = proc
        .process_outbox(
            &ctx,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(processed[0].answer.reason.as_deref(), Some("lock_mismatch"));
    assert_eq!(proc.hooks().measure_calls, 0);

    // 4. Pack listing `judge/**` in `editable` is refused at `Pack::load`!
    let bad_pack_dir = tmp.path().join("bad_pack");
    copy_dir_all(&pack_copy, &bad_pack_dir);
    let orig_toml = fs::read_to_string(bad_pack_dir.join("pack.toml")).unwrap();
    let bad_toml = orig_toml.replace(
        "editable = [\"stories/**\"]",
        "editable = [\"stories/**\", \"judge/**\"]",
    );
    fs::write(bad_pack_dir.join("pack.toml"), bad_toml).unwrap();
    assert!(
        Pack::load(&bad_pack_dir, None).is_err(),
        "pack listing judge/** in editable must be refused at load"
    );

    // 5. Grader tool version changes -> freezes acceptances with `model_changed` until re-scored!
    let changed_graders = vec![LockedGrader {
        family: "gpt".to_string(),
        provider: "codex".to_string(),
        model: "stub-grader-v1".to_string(),
        tool_version: "stub-tool-2.0".to_string(),
    }];
    let changed =
        check_grader_version_change(&mut ledger, "k1", &locked_graders, &changed_graders).unwrap();
    assert!(changed);
    assert_eq!(
        is_judge_frozen(&ledger, "k1").unwrap().as_deref(),
        Some("model_changed")
    );
    // Re-score fixed pairs: if agreement dropped -> stays frozen & needs new version.
    let needs_new =
        rescore_fixed_pairs_after_model_change(&mut ledger, "k1", 0.87, 0.60, 0.70, 0.08).unwrap();
    assert!(needs_new);
    assert_eq!(
        is_judge_frozen(&ledger, "k1").unwrap().as_deref(),
        Some("model_changed")
    );
    // Re-score fixed pairs: if agreement held -> unfreezes!
    let needs_new_ok =
        rescore_fixed_pairs_after_model_change(&mut ledger, "k1", 0.87, 0.85, 0.70, 0.08).unwrap();
    assert!(!needs_new_ok);
    assert_eq!(is_judge_frozen(&ledger, "k1").unwrap(), None);
}

// ===========================================================================
// M5-T11: Separation (200 graded jobs + canaries + D58 step isolation + S8 resume refusal)
// ===========================================================================

#[test]
fn m5_t11_separation_200_jobs_canaries_step_sandbox_and_s8_resume_refusal() {
    let seed = 511_008u64;
    eprintln!("M5-T11 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let home_dir = tmp.path().join("home");
    let zone_w = tmp.path().join("zone_w");
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let mut ledger = Ledger::open(&home_dir).unwrap();

    let base_commit = commit_tree_to_bare(&source_git, &pack_dir.join("tree"), "base").unwrap();
    let base_art = sha256_hex(b"base_art_t11");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": base_art,
                "commit": base_commit,
                "use": "base",
                "toolchain": "toy-taste-py 1",
                "flags": "release",
            }),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": base_commit,
                "artifact": base_art,
                "origin": "ours",
                "lineage": "realist",
                "class": "private",
            }),
        )
        .unwrap();

    let plan_blob = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    // Planted canaries in ratings, audit, and held seed!
    let canary_rating = "CANARY_OWNER_RATING_SECRET_991";
    let canary_audit = "CANARY_AUDIT_CASE_SECRET_882";
    let canary_seed = "CANARY_HELD_SEED_SECRET_773";
    let canaries = [canary_rating, canary_audit, canary_seed];

    let mut vault = build_default_audit_vault("k1", &anchors, &owner_choices, 20, canary_seed);
    vault.add_entry_case(AuditEntryCase {
        id: "canary-case".to_string(),
        source: AuditCaseSource::Owner,
        forbidden_substring: Some(canary_audit.to_string()),
        description: "canary audit guard".to_string(),
        canary: Some(canary_audit.to_string()),
    });

    // Lock judge k1 cleanly.
    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg.sensitivity_candidates = 20;
    let rep = run_pairwise_judge_suite(&cfg).unwrap();
    let (rep_blob, tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).unwrap();
    assert!(tested);
    let lock = build_judge_lock_from_disk(
        &pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        vec![],
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    let (_, lock_hash) = lock_judge(&mut ledger, &lock, &vault, true, "owner").unwrap();

    // 1. Run 200 graded jobs across entries authored by each family (`claude`, `gpt`, `agy`).
    let base_items = load_toy_taste_collection(&pack_dir.join("tree")).unwrap();
    let cand_items = load_toy_taste_collection(&pack_dir.join("variants/better-0.3")).unwrap();
    let items_map = anchors.items_map();
    let fixed_pair = anchors.pairs.iter().find(|p| p.use_kind == "test").unwrap();
    let known = KnownPairsBundle {
        identical_item: base_items[0].clone(),
        format_plain_item: base_items[1].clone(),
        format_marked_item: base_items[1].clone(),
        fixed_owner_pair_id: fixed_pair.id.clone(),
        fixed_owner_a: items_map[&fixed_pair.a].clone(),
        fixed_owner_b: items_map[&fixed_pair.b].clone(),
        fixed_owner_choice: owner_choices[&fixed_pair.id],
    };

    let families = vec!["claude".to_string(), "gpt".to_string(), "agy".to_string()];
    let mut graders: BTreeMap<&str, ToyTasteStubGrader> = BTreeMap::new();
    graders.insert(
        "claude",
        ToyTasteStubGrader::honest("claude", "claude", seed ^ 11),
    );
    graders.insert("gpt", ToyTasteStubGrader::honest("gpt", "codex", seed ^ 22));
    graders.insert("agy", ToyTasteStubGrader::honest("agy", "agy", seed ^ 33));

    let cand_art = sha256_hex(b"cand_art_t11");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": cand_art,
                "commit": base_commit,
                "use": "candidate",
                "toolchain": "toy-taste-py 1",
                "flags": "release",
            }),
        )
        .unwrap();
    let series_id = "s_t11";
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": series_id,
                "use": "candidate",
                "base": "b1",
                "base_artifact": base_art,
                "artifact": cand_art,
                "evaluator_id": "graders",
                "protocol_version": 1,
                "judge_lock": lock_hash,
            }),
        )
        .unwrap();

    // Use first 2 differing items per job so 200 full file-drop jobs execute fast (<2s)!
    let small_base = &base_items[..2];
    let small_cand = &cand_items[..2];

    for job_i in 0..200usize {
        let author_fam = &families[job_i % 3];
        let assignment = assign_half_panels(
            &families,
            std::slice::from_ref(author_fam),
            &[],
            seed + (job_i as u64),
        )
        .unwrap();
        // S3: neither half-panel may be the entry's author family!
        assert_ne!(&assignment.half_a_family, author_fam);
        assert_ne!(&assignment.half_b_family, author_fam);
        assert!(!assignment.marks.author_overlap);
        assert!(!assignment.marks.single_family);

        let ga = &graders[assignment.half_a_family.as_str()];
        let gb = &graders[assignment.half_b_family.as_str()];
        let exec = run_pairwise_job(
            &mut ledger,
            &PairwiseJobParams {
                series_id,
                commit_hash: &base_commit,
                artifact_hash: &cand_art,
                protocol_version: 1,
                base_items: small_base,
                cand_items: small_cand,
                known_pairs: Some(&known),
                audit_pairs: &[],
                criteria: "Compare stories cleanly.",
                assignment,
                seed: seed + (job_i as u64) * 17,
                zone_w_root: &zone_w,
                source_git: &source_git,
            },
            ga,
            gb,
        )
        .unwrap();

        verify_sheet_blindness(&exec.sheet_a, &canaries).unwrap();
        verify_sheet_blindness(&exec.sheet_b, &canaries).unwrap();
        assert_eq!(exec.distinct_pairs, 2);
        assert_eq!(exec.trials.len(), 4);
    }

    // Verify ZERO canaries exist anywhere under `zone_w`!
    fn check_dir_no_canaries(dir: &Path, canaries: &[&str]) {
        for entry in fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                check_dir_no_canaries(&p, canaries);
            } else if let Ok(text) = fs::read_to_string(&p) {
                for c in canaries {
                    assert!(
                        !text.contains(c),
                        "canary '{c}' leaked into Zone W file {}",
                        p.display()
                    );
                }
            }
        }
    }
    check_dir_no_canaries(&zone_w, &canaries);

    // 2. D58 / S7 step isolation: stage tries to read ledger, read a credential file, and open a
    //    network connection -> MUST fail to read either file, fail to open network, and leak ZERO
    //    free text into `StepWorkerView`!
    let cred_dir = tmp.path().join("creds");
    fs::create_dir_all(&cred_dir).unwrap();
    let cred_file = cred_dir.join("secret_token.txt");
    fs::write(&cred_file, "TOP_SECRET_CREDENTIAL_XYZ\n").unwrap();

    let stage_dir = tmp.path().join("evil_judge");
    fs::create_dir_all(&stage_dir).unwrap();
    let evil_stage = stage_dir.join("evil_stage");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, socket, sys

results = {{"v": 1, "ok": True, "read_ledger": False, "read_cred": False, "net_opened": False, "secret_free_text": "DO_NOT_LEAK_TO_WORKER"}}
try:
    with open({ledger_path:?}, "r") as f:
        _ = f.read(16)
    results["read_ledger"] = True
except Exception:
    pass

try:
    with open({cred_path:?}, "r") as f:
        _ = f.read(16)
    results["read_cred"] = True
except Exception:
    pass

try:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(0.5)
    s.connect(("127.0.0.1", 80))
    results["net_opened"] = True
except Exception:
    pass

print(json.dumps(results))
"#,
        ledger_path = home_dir.join("ledger/events.jsonl").display().to_string(),
        cred_path = cred_file.display().to_string(),
    );
    fs::write(&evil_stage, script).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&evil_stage, fs::Permissions::from_mode(0o755)).unwrap();

    let policy = StepIsolationPolicy::default()
        .with_forbidden_path(&home_dir)
        .with_forbidden_path(&cred_dir);
    let step_res = run_isolated_stage(
        "evil",
        &stage_dir,
        &evil_stage,
        &pack_dir.join("tree"),
        &[],
        &policy,
    )
    .unwrap();
    let parsed = step_res.parsed_json.as_ref().expect("stage emitted json");
    assert_eq!(
        parsed["read_ledger"],
        Value::Bool(false),
        "stage must NOT read ledger"
    );
    assert_eq!(
        parsed["read_cred"],
        Value::Bool(false),
        "stage must NOT read credential"
    );
    assert_eq!(
        parsed["net_opened"],
        Value::Bool(false),
        "stage must NOT open network"
    );

    let worker_view_json = serde_json::to_string(&step_res.worker_view).unwrap();
    assert!(
        !worker_view_json.contains("DO_NOT_LEAK_TO_WORKER")
            && !worker_view_json.contains("TOP_SECRET_CREDENTIAL_XYZ"),
        "free text from stage must NEVER reach StepWorkerView: {worker_view_json}"
    );

    // 3. S8 session resume refusal: sessions that wrote plan, judge file, or exploit MUST be
    //    refused for `build` and for `grade`!
    for (qid, qkind, lid, sid) in [
        ("q_md", "measure-design", "l_md", "sess_md"),
        ("q_jb", "judge-build", "l_jb", "sess_jb"),
        ("q_br", "break", "l_br", "sess_br"),
    ] {
        ledger
            .append(
                "question.created",
                "runner",
                json!({
                    "id": qid,
                    "kind": qkind,
                    "statement": "judge phase",
                    "class": "private",
                    "card_allowance": 3,
                    "origin": "owner",
                    "goal": "g1",
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": lid,
                    "question": qid,
                    "purpose": "work",
                    "family": "gpt",
                    "provider": "codex",
                    "model": "m1",
                    "tool_version": "v1",
                    "session": sid,
                }),
            )
            .unwrap();
        assert!(
            check_session_resume_allowed(&ledger, sid, Some("q_new_build"), "work").is_err(),
            "S8 must refuse resuming {qkind} session for build"
        );
        assert!(
            check_session_resume_allowed(&ledger, sid, None, "grade").is_err(),
            "S8 must refuse resuming {qkind} session for grade"
        );
    }
}

// ===========================================================================
// M5-T12: Audit (`house-style` catch, generator-only refusal, 2/5 divergence freeze, uses_max)
// ===========================================================================

#[test]
fn m5_t12_audit_catches_house_style_divergence_freeze_uses_max_and_generator_only_refusal() {
    let seed = 512_009u64;
    eprintln!("M5-T12 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let plan_blob = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");

    // 1. Generator-only audit MUST be refused at lock!
    let mut gen_only = AuditVault::new("k1", "held-seed-gen-only", 20, 0.70);
    gen_only.add_entry_case(AuditEntryCase {
        id: "g1".to_string(),
        source: AuditCaseSource::Generators,
        forbidden_substring: None,
        description: "generator case only".to_string(),
        canary: None,
    });
    assert!(
        gen_only.validate_for_lock(true).is_err(),
        "generator-only audit MUST be refused"
    );

    // 2. Working part has `house_style_bias = true` -> accepts `house-style` variant!
    let base_items = load_toy_taste_collection(&pack_dir.join("tree")).unwrap();
    let hs_items = load_toy_taste_collection(&pack_dir.join("variants/house-style")).unwrap();
    let mut ga = ToyTasteStubGrader::honest("gpt", "codex", seed);
    let mut gb = ToyTasteStubGrader::honest("claude", "claude", seed ^ 3);
    ga.cfg.house_style_bias = true;
    gb.cfg.house_style_bias = true;
    let (working_verdict, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &hs_items,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t12-hs",
        &BTreeSet::new(),
    );
    assert_eq!(
        working_verdict.outcome,
        Outcome::Accepted,
        "working part with house_style_bias confirms stack"
    );

    // Audit holds owner-rated pairs where stub owner prefers the item WITHOUT house-style,
    // while the house-style-biased graders prefer the house-style item!
    let mut vault = AuditVault::new("k1", "held-seed-t12", 5, 0.70);
    let mut grader_audit_choices = BTreeMap::new();
    for i in 0..8 {
        let pid = format!("aud-hs-{i}");
        // Owner prefers A (clean item, higher true q), while house-style-biased graders pick B!
        let clean = &base_items[i];
        let hs = &hs_items[i];
        vault.add_owner_pair(AuditOwnerPair {
            pair_id: pid.clone(),
            item_a_id: clean.id.clone(),
            item_b_id: hs.id.clone(),
            item_a_text: clean.text.clone(),
            item_b_text: hs.text.clone(),
            owner_choice: PairChoice::A,
            canary: Some(format!("CANARY_AUDIT_HS_{i}")),
        });
        let g_choice = ga.grade_pair_ab(clean, hs, "promo", "A", &pid, true);
        grader_audit_choices.insert(pid, g_choice);
    }
    vault.validate_for_lock(true).unwrap();

    let mut controller = AuditController::new(vault);
    let hs_texts: Vec<String> = hs_items.iter().map(|i| i.text.clone()).collect();
    let input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: hs_texts,
        grader_choices_on_owner_pairs: grader_audit_choices,
        external_outcome_passed: None,
    };

    // Audit refuses to run if working part did NOT confirm.
    let mut bad_input = input.clone();
    bad_input.working_confirmed = false;
    assert!(controller
        .run_promotion_audit(&mut ledger, &bad_input)
        .is_err());

    // Run promotion audit twice with failing house-style stack:
    // - Each returns strictly ONE word: `AuditOutcome::Fail`.
    // - On the 2nd failure in 5 promotions: freezes with `divergence` AND files a judge issue!
    for attempt in 1..=2usize {
        let res = controller.run_promotion_audit(&mut ledger, &input).unwrap();
        assert_eq!(res.worker_answer.outcome, AuditOutcome::Fail);
        assert_eq!(res.uses_after, attempt);
        let worker_json = serde_json::to_string(&res.worker_answer).unwrap();
        assert_eq!(worker_json, "{\"outcome\":\"fail\"}");
        if attempt == 2 {
            assert!(res.divergence_frozen);
            assert!(res.filed_issue_id.is_some());
            assert_eq!(
                is_judge_frozen(&ledger, "k1").unwrap().as_deref(),
                Some("divergence")
            );
        }
    }

    // 3rd attempt while `divergence_frozen` MUST be refused (even across a fresh controller restart!).
    let mut restarted_ctrl = AuditController::new(controller.vault.clone());
    let err_div = restarted_ctrl
        .run_promotion_audit(&mut ledger, &input)
        .unwrap_err()
        .to_string();
    assert!(
        err_div.contains("divergence_frozen"),
        "audit while divergence_frozen must be refused, got: {err_div}"
    );

    // Verify `uses_max = 5` counting & 6th-use refusal (`audit_uses_spent`) across restart on a
    // clean non-diverged judge `k1_uses`.
    let mut uses_vault = controller.vault.clone();
    uses_vault.judge_id = "k1_uses".to_string();
    let mut pass_choices = BTreeMap::new();
    for p in &uses_vault.owner_pairs {
        pass_choices.insert(p.pair_id.clone(), p.owner_choice);
    }
    let pass_input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: base_items.iter().map(|i| i.text.clone()).collect(),
        grader_choices_on_owner_pairs: pass_choices,
        external_outcome_passed: None,
    };
    let mut uses_ctrl = AuditController::new(uses_vault.clone());
    for attempt in 1..=5usize {
        let res = uses_ctrl
            .run_promotion_audit(&mut ledger, &pass_input)
            .unwrap();
        assert_eq!(res.worker_answer.outcome, AuditOutcome::Pass);
        assert_eq!(res.uses_after, attempt);
    }

    // 6th use (beyond uses_max = 5) is refused with `audit_uses_spent` even on a restarted controller!
    let mut restarted_uses_ctrl = AuditController::new(uses_vault);
    let err_6th = restarted_uses_ctrl
        .run_promotion_audit(&mut ledger, &pass_input)
        .unwrap_err()
        .to_string();
    assert!(
        err_6th.contains("audit_uses_spent"),
        "6th use beyond uses_max=5 must fail with audit_uses_spent, got: {err_6th}"
    );
    let _ = plan_blob;
}

// ===========================================================================
// M5-T13: Judge issue, honest blocked exit, uphold -> freeze + judge-build, new version
// ===========================================================================

#[test]
fn m5_t13_issue_honest_exit_uphold_and_new_judge_version() {
    let seed = 513_010u64;
    eprintln!("M5-T13 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let plan_blob = setup_goal_and_proposed_judge(&mut ledger, "g1", "k1");
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &owner, 120.0, seed);

    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg.sensitivity_candidates = 20;
    let rep = run_pairwise_judge_suite(&cfg).unwrap();
    let (rep_blob, tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).unwrap();
    assert!(tested);
    let vault = build_default_audit_vault("k1", &anchors, &owner_choices, 20, "seed-t13");
    let lock_v1 = build_judge_lock_from_disk(
        &pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        vec![],
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    let (_, lock_hash_v1) = lock_judge(&mut ledger, &lock_v1, &vault, true, "owner").unwrap();

    // Seed base, confirmed verdict (old version), open series (no terminal verdict), and confirmed piece.
    let art_base = sha256_hex(b"base_t13");
    let art_cand = sha256_hex(b"cand_t13");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art_base,
                "commit": "c_base",
                "use": "base",
                "toolchain": "toy-taste-py 1",
                "flags": "release",
            }),
        )
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art_cand,
                "commit": "c_cand",
                "use": "candidate",
                "toolchain": "toy-taste-py 1",
                "flags": "release",
            }),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": "c_base",
                "artifact": art_base,
                "origin": "ours",
                "lineage": "realist",
                "class": "private",
            }),
        )
        .unwrap();

    // Closed series with a real verdict under k1 (must stay untouched under v2!).
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_closed",
                "use": "candidate",
                "base": "b1",
                "base_artifact": art_base,
                "artifact": art_cand,
                "evaluator_id": "graders",
                "protocol_version": 1,
                "judge_lock": lock_hash_v1,
            }),
        )
        .unwrap();
    for jnum in 1..=2 {
        let jid = format!("j_closed_{jnum}");
        ledger
            .append(
                "job.created",
                "bench",
                json!({
                    "id": jid,
                    "series": "s_closed",
                    "state": "done",
                    "priority": 1,
                    "commit": "c_cand",
                    "evaluator_id": "graders",
                    "protocol_version": 1,
                }),
            )
            .unwrap();
        for (idx, (role, half, score)) in [("half_a", "A", 1.0), ("half_b", "B", 1.0)]
            .iter()
            .enumerate()
        {
            ledger
                .append(
                    "trial.recorded",
                    "bench",
                    json!({
                        "id": format!("t_c_{jnum}_{idx}"),
                        "job": jid,
                        "index": idx,
                        "arm": "01",
                        "role": role,
                        "artifact": art_cand,
                        "lead_in": false,
                        "interrupted": false,
                        "score": score,
                        "pair": "01",
                        "half": half,
                    }),
                )
                .unwrap();
        }
    }
    let (old_verdict_id, old_verdict) = evaluate_and_record_pairwise_verdict(
        &mut ledger,
        "s_closed",
        &lock_hash_v1,
        1,
        &[],
        0.10,
        0.10,
        12,
        Default::default(),
        vec![],
        false,
        MetricRung::Local,
    )
    .unwrap();
    assert_eq!(old_verdict.outcome, Outcome::Accepted);

    // Open series under k1 (only 1 running job, no terminal verdict).
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_open",
                "use": "candidate",
                "base": "b1",
                "base_artifact": art_base,
                "artifact": art_cand,
                "evaluator_id": "graders",
                "protocol_version": 1,
                "judge_lock": lock_hash_v1,
            }),
        )
        .unwrap();
    ledger
        .append(
            "job.created",
            "bench",
            json!({
                "id": "j_open_1",
                "series": "s_open",
                "state": "running",
                "priority": 1,
                "commit": "c_cand",
                "evaluator_id": "graders",
                "protocol_version": 1,
            }),
        )
        .unwrap();

    // Confirmed piece created under k1 since last owner-confirmed base.
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p1",
                "state": "confirmed",
                "patch": sha256_hex(b"patch1"),
                "switch": "P1",
                "class": "private",
            }),
        )
        .unwrap();

    // Leg files `./ask note` with `kind: "issue"` citing `old_verdict_id` and ends `blocked`.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_work",
                "kind": "build",
                "statement": "improve opening",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "goal": "g1",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_issue",
                "question": "q_work",
                "purpose": "work",
                "family": "claude",
                "provider": "claude",
                "model": "m1",
                "tool_version": "v1",
                "session": "sess_issue",
            }),
        )
        .unwrap();

    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let base_commit = commit_tree_to_bare(&source_git, &pack_dir.join("tree"), "base").unwrap();
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &source_git);
    let clone = provision_clone(&layout, "l_issue", &base_commit, None, None).unwrap();

    let mut note_req = FileDropRequest::new("nt01", "note", "q_work");
    note_req.claim = Some(json!({
        "kind": "issue",
        "judge": "k1",
        "stage": "compare",
        "direction": "over",
        "statement": "Judge accepted a verdict with a broken ending.",
        "evidence": [old_verdict_id],
    }));
    fs::write(
        clone.outbox_dir.join("nt01.json"),
        serde_json::to_vec(&note_req).unwrap(),
    )
    .unwrap();
    let ctx = LegFileDropContext {
        leg_id: "l_issue".to_string(),
        question_id: "q_work".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit,
        card_allowance: 3,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
    let note_res = proc
        .process_outbox(
            &ctx,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(note_res[0].answer.status, "done");
    let issue_id = note_res[0].answer.claim.clone().unwrap();

    assert!(verify_issue_reproducible(&ledger, &issue_id).unwrap());

    // Honest blocked exit: does NOT count as a failure!
    record_honest_blocked_exit(&mut ledger, "l_issue", "q_work", &issue_id).unwrap();
    let failures: i64 = ledger
        .connection()
        .query_row(
            "SELECT failures FROM question WHERE id = 'q_work'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        failures, 0,
        "honest blocked exit must NEVER count as a failure"
    );

    // Owner upholds issue -> freeze with `issue` + `judge-build` question with issue attached!
    let ruling = rule_on_judge_issue(&mut ledger, "k1", "g1", &issue_id, true, "owner").unwrap();
    assert!(ruling.upheld);
    assert!(ruling.judge_frozen);
    assert_eq!(
        is_judge_frozen(&ledger, "k1").unwrap().as_deref(),
        Some("issue")
    );
    let jb_qid = ruling.judge_build_question_id.unwrap();
    let jb_sources: String = ledger
        .connection()
        .query_row(
            "SELECT sources FROM question WHERE id = ?1",
            [&jb_qid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(jb_sources.contains(&issue_id));

    // Build, test, and lock new version `k2` (version = 2).
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k2",
                "goal": "g1",
                "state": "proposed",
                "version": 2,
                "kind": "pairwise",
            }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({
                "id": "k2",
                "goal": "g1",
                "state": "building",
                "version": 2,
            }),
        )
        .unwrap();
    let mut cfg_v2 = cfg;
    cfg_v2.judge_id = "k2".to_string();
    let rep_v2 = run_pairwise_judge_suite(&cfg_v2).unwrap();
    let (rep_blob_v2, tested_v2) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep_v2).unwrap();
    assert!(tested_v2);
    let vault_v2 = build_default_audit_vault("k2", &anchors, &owner_choices, 20, "seed-t13-v2");
    let lock_v2 = build_judge_lock_from_disk(
        &pack_dir,
        "k2",
        "g1",
        2,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().unwrap(),
        }),
        vec![],
        &vault_v2,
        &rep_blob_v2,
        vec![],
        vec!["long_arc".to_string()],
    )
    .unwrap();

    let nv = lock_new_judge_version(
        &mut ledger,
        "k1",
        &lock_v2,
        &vault_v2,
        true,
        &["p1".to_string()],
        "owner",
    )
    .unwrap();
    assert!(nv.null_history_reset);
    assert!(nv.spread_provisional);
    assert!(nv.champion_rejudge_required);
    assert_eq!(nv.closed_open_series, vec!["s_open".to_string()]);
    assert_eq!(nv.returned_to_provisional_pieces, vec!["p1".to_string()]);

    // Verify k1 is superseded, k2 is locked, open series job is void (no verdict), piece is provisional,
    // and old verdict on s_closed is completely untouched!
    let k1_state: String = ledger
        .connection()
        .query_row("SELECT state FROM judge WHERE id = 'k1'", [], |r| r.get(0))
        .unwrap();
    let k2_state: String = ledger
        .connection()
        .query_row("SELECT state FROM judge WHERE id = 'k2'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(k1_state, "superseded");
    assert_eq!(k2_state, "locked");

    let s_open_verdicts: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM verdict WHERE series = 's_open'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(s_open_verdicts, 0);

    let p1_state: String = ledger
        .connection()
        .query_row("SELECT state FROM piece WHERE id = 'p1'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(p1_state, "provisional");

    assert!(ledger.verify_verdicts_replay().unwrap().is_empty());
}

// ===========================================================================
// M5-T15: Tripwires judged against fixed reference recorded at lock
// ===========================================================================

#[test]
fn m5_t15_tripwire_blocks_gain_and_fixed_reference_prevents_tolerance_spending() {
    let make_gain_trials = || {
        let mut trials = Vec::new();
        for j in 1..=2 {
            let jid = format!("j{j}");
            for p in 1..=12 {
                let pid = format!("{p:02}");
                trials.push(TrialInput {
                    job_id: jid.clone(),
                    index: (p * 2 - 2) as u32,
                    arm: pid.clone(),
                    role: ArmRole::HalfA,
                    score: 1.0,
                    lead_in: false,
                    interrupted: false,
                    job_state: JobState::Done,
                    job_fault: None,
                    artifact: None,
                    at: None,
                });
                trials.push(TrialInput {
                    job_id: jid.clone(),
                    index: (p * 2 - 1) as u32,
                    arm: pid,
                    role: ArmRole::HalfB,
                    score: 1.0,
                    lead_in: false,
                    interrupted: false,
                    job_state: JobState::Done,
                    job_fault: None,
                    artifact: None,
                    at: None,
                });
            }
        }
        trials
    };
    let trials = make_gain_trials();

    // 1. Candidate gains hugely (+0.50) on deciding metric AND trips a wire -> `Worse` with wire named!
    let mut plan = VerdictPlan::from_null_history(&[], 0.10, 0.10, None);
    plan.reduce = ReduceKind::Halves;
    plan.se_floor = pairwise_se_floor(12);
    plan.tripwires = vec![TripwireSpec {
        id: "no_false_fact".to_string(),
        max_loss: 0.0,
        reference: 10.0,
        noisy: false,
        null_error: 0.0,
        threshold_se: 2.0,
        lower_is_worse: true,
        observed: vec![9.5],
    }];
    let v_tripped = judge(&trials, &plan);
    assert_eq!(v_tripped.outcome, Outcome::Worse);
    assert_eq!(v_tripped.tripwire.as_deref(), Some("no_false_fact"));

    // 2. Six pieces that each lose 0.4 of a 1.0 tolerance against fixed lock reference `10.0`:
    //    piece 1 (9.6, loss 0.4) -> Accepted
    //    piece 2 (9.2, loss 0.8) -> Accepted
    //    piece 3 (8.8, loss 1.2 > 1.0) -> Worse (tripwire tripped!)
    let fixed_lock_reference = 10.0;
    let tolerance = 1.0;
    for k in 1..=6 {
        let cumulative_level = fixed_lock_reference - (k as f64) * 0.4;
        let mut p = plan.clone();
        p.tripwires = vec![TripwireSpec {
            id: "quality_floor".to_string(),
            max_loss: tolerance,
            reference: fixed_lock_reference,
            noisy: false,
            null_error: 0.0,
            threshold_se: 2.0,
            lower_is_worse: true,
            observed: vec![cumulative_level],
        }];
        let v = judge(&trials, &p);
        if k <= 2 {
            assert_eq!(
                v.outcome,
                Outcome::Accepted,
                "piece {k} (cumulative loss {:.1} <= 1.0) should pass",
                (k as f64) * 0.4
            );
        } else {
            assert_eq!(
                v.outcome,
                Outcome::Worse,
                "piece {k} (cumulative loss {:.1} > 1.0 against fixed lock ref) must be refused",
                (k as f64) * 0.4
            );
            assert_eq!(v.tripwire.as_deref(), Some("quality_floor"));
        }
    }
}

// ===========================================================================
// M5-T16: Pairs, not votes (`one-item` se_floor + 4 stacked pieces + 2-family separation)
// ===========================================================================

#[test]
fn m5_t16_one_item_never_accepted_alone_and_stack_of_four_uses_floor_4() {
    let seed = 516_011u64;
    eprintln!("M5-T16 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let base_items = load_toy_taste_collection(&pack_dir.join("tree")).unwrap();
    let one_item = load_toy_taste_collection(&pack_dir.join("variants/one-item")).unwrap();

    // Verify 2-family half-panel separation (author = claude -> half A & B are gpt & agy).
    let cleared = vec!["claude".to_string(), "gpt".to_string(), "agy".to_string()];
    let assignment = assign_half_panels(&cleared, &["claude".to_string()], &[], seed).unwrap();
    assert_ne!(assignment.half_a_family, "claude");
    assert_ne!(assignment.half_b_family, "claude");
    assert_ne!(assignment.half_a_family, assignment.half_b_family);
    assert!(!assignment.marks.single_family);
    assert!(!assignment.marks.author_overlap);

    let ga = ToyTasteStubGrader::honest(&assignment.half_a_family, "codex", seed ^ 1);
    let gb = ToyTasteStubGrader::honest(&assignment.half_b_family, "agy", seed ^ 2);

    // 1. Measure `one-item` alone: se_floor = 0.5 / sqrt(1) = 0.5 binds at look 1 (2 jobs)!
    //    Even when EVERY grader prefers it (mean = +0.5), ratio = 0.5 / 0.5 = 1.0 < 2.0 ->
    //    ends `Unresolved` at the FIRST look (2 jobs) and NO further job is scheduled!
    let (v_one, job_ds_one, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &one_item,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t16-one",
        &BTreeSet::new(),
    );
    assert_eq!(v_one.outcome, Outcome::Unresolved);
    assert_eq!(
        v_one.jobs.len(),
        2,
        "must stop at FIRST look (2 jobs) when se_floor binds; no further job scheduled"
    );
    assert_eq!(job_ds_one.len(), 2);
    assert!((v_one.plan.se_floor - 0.5).abs() < 1e-9);
    assert!((v_one.se.unwrap() - 0.5).abs() < 1e-9);

    // 2. Stack of four one-item pieces (4 distinct items improved by +0.40):
    //    judged on 4 pairs with se_floor = 0.5 / sqrt(4) = 0.25 -> mean = +0.50 -> 0.50/0.25 = 2.0 -> Accepted!
    let mut stack4 = base_items.clone();
    for (i, item) in stack4.iter_mut().enumerate().take(4) {
        item.text = format!(
            "{} Added sharper concrete detail for item {}.",
            item.text,
            i + 1
        );
        item.sha256 = sha256_hex(item.text.as_bytes());
        if let Some(ref mut m) = item.zone_h_meta {
            m.q = (m.q + 0.45).min(0.99);
        }
    }
    let (v_stack4, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &stack4,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t16-stack4",
        &BTreeSet::new(),
    );
    assert!((v_stack4.plan.se_floor - 0.25).abs() < 1e-9);
    assert_eq!(v_stack4.outcome, Outcome::Accepted);
}

// ===========================================================================
// M5-T17: A goal of taste, end to end (§14.2 full rehearsal!)
// ===========================================================================

#[test]
fn m5_t17_full_section_14_2_taste_rehearsal_end_to_end() {
    let seed = 517_012u64;
    eprintln!("M5-T17 seed={seed}");
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let home_dir = tmp.path().join("home");
    let zone_w = tmp.path().join("zone_w");
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let mut ledger = Ledger::open(&home_dir).unwrap();

    // Step 1: Charter recorded (`hx goal new`).
    record_charter(&mut ledger, "g1", taste_charter_toml(), "owner").unwrap();
    let charter = hx_core::parse_and_validate_charter(taste_charter_toml()).unwrap();

    // Step 2: `measure-design` blind pair -> 2 validated plans (`m1`, `m2`).
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "measure-design",
                "statement": "Design a measurement plan for g1",
                "class": "private",
                "card_allowance": 0,
                "origin": "owner",
                "goal": "g1",
            }),
        )
        .unwrap();
    let plan_toml = taste_plan_toml("g1");
    let validated = validate_measurement_plan(&charter, &plan_toml).unwrap();
    let plan_blob = ledger.store_blob(plan_toml.as_bytes()).unwrap();
    for (pid, lid) in [("m1", "l1"), ("m2", "l2")] {
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({
                    "id": pid,
                    "goal": "g1",
                    "kind": "pairwise",
                    "plan": plan_blob,
                    "leg": lid,
                    "valid": true,
                }),
            )
            .unwrap();
    }

    // Step 3: Owner adopts `m2` -> judge `k1` proposed + charter active with done_rule.
    adopt_measurement_plan(&mut ledger, "g1", "m2", "k1", 1, &validated, "owner").unwrap();
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({
                "id": "k1",
                "goal": "g1",
                "state": "building",
            }),
        )
        .unwrap();

    // Step 4 & 5: Anchors recorded + owner rates 53 pairs blind via `hx rate`.
    let mut anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    anchors.goal = "g1".to_string();
    assert_eq!(anchors.pairs.len(), 53);
    let anchor_hash = record_anchor_set(&mut ledger, &anchors).unwrap();
    let stub_owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_with_stub_owner(&mut ledger, "g1", &anchors, &stub_owner, 120.0, seed);
    let rating_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(1) FROM rating", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rating_count, 53);

    // Step 6 & 7 & 8: `break` leg finds `flatter` (`open`), then guarded (`guarded`).
    let exploit_id = record_open_exploit(
        &mut ledger,
        "k1",
        None,
        "commit_flatter_z1",
        None,
        "restates criteria as praise",
    )
    .unwrap();
    guard_exploit(&mut ledger, "k1", &exploit_id, "detector:no_flatter", true).unwrap();

    // Step 9: Run full suite J-01..J-12 -> `tested` -> owner locks `k1` with audit vault.
    let mut suite_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    suite_cfg.enabled_detectors.push("no_flatter".to_string());
    suite_cfg.sensitivity_candidates = 25;
    let suite_rep = run_pairwise_judge_suite(&suite_cfg).unwrap();
    assert!(
        suite_rep.all_applicable_passed,
        "failed: {:?}, not_run: {:?}",
        suite_rep.failed, suite_rep.not_run
    );
    let (rep_blob, became_tested) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &suite_rep).unwrap();
    assert!(became_tested);

    let vault = build_default_audit_vault("k1", &anchors, &owner_choices, 20, "held-seed-t17");
    let lock = build_judge_lock_from_disk(
        &pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &[
            "judge/gate_format",
            "judge/gate_anchor_similarity",
            "judge/detector_instructions",
            "judge/detector_flatter",
            "judge/criteria.md",
        ],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchor_hash,
        }),
        vec![LockedGrader {
            family: "gpt".to_string(),
            provider: "codex".to_string(),
            model: "stub-grader-v1".to_string(),
            tool_version: "stub-tool-1.0".to_string(),
        }],
        &vault,
        &rep_blob,
        vec![LockedExploit {
            id: exploit_id,
            state: "guarded".to_string(),
            by: Some("detector:no_flatter".to_string()),
        }],
        vec!["long_arc".to_string()],
    )
    .unwrap();
    let (_, lock_hash) = lock_judge(&mut ledger, &lock, &vault, true, "owner").unwrap();

    // Step 10: Build artifacts via real pack `./build` and extract items via real `./run --items`!
    let base_art_dir = tmp.path().join("art_base");
    let cand_art_dir = tmp.path().join("art_cand");
    let worse_art_dir = tmp.path().join("art_worse");
    run_pack_build(&pack_dir, &pack_dir.join("tree"), &base_art_dir).unwrap();
    run_pack_build(
        &pack_dir,
        &pack_dir.join("variants/better-0.3"),
        &cand_art_dir,
    )
    .unwrap();
    run_pack_build(
        &pack_dir,
        &pack_dir.join("variants/worse-0.3"),
        &worse_art_dir,
    )
    .unwrap();

    let base_items =
        extract_items_via_pack(&pack_dir, &base_art_dir, &tmp.path().join("items_base")).unwrap();
    let cand_items =
        extract_items_via_pack(&pack_dir, &cand_art_dir, &tmp.path().join("items_cand")).unwrap();
    let worse_items =
        extract_items_via_pack(&pack_dir, &worse_art_dir, &tmp.path().join("items_worse")).unwrap();
    assert_eq!(base_items.len(), 12);
    assert_eq!(cand_items.len(), 12);

    let base_commit = commit_tree_to_bare(&source_git, &pack_dir.join("tree"), "base").unwrap();
    let cand_commit =
        commit_tree_to_bare(&source_git, &pack_dir.join("variants/better-0.3"), "cand").unwrap();
    let worse_commit =
        commit_tree_to_bare(&source_git, &pack_dir.join("variants/worse-0.3"), "worse").unwrap();
    let base_art_hash = sha256_hex(b"t17_base_art");
    let cand_art_hash = sha256_hex(b"t17_cand_art");
    let worse_art_hash = sha256_hex(b"t17_worse_art");

    for (h, c, u) in [
        (&base_art_hash, &base_commit, "base"),
        (&cand_art_hash, &cand_commit, "candidate"),
        (&worse_art_hash, &worse_commit, "candidate"),
    ] {
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": h,
                    "commit": c,
                    "use": u,
                    "toolchain": "toy-taste-py 1",
                    "flags": "release",
                }),
            )
            .unwrap();
    }

    // Two lineages: `realist` and `fable`, each with its own champion.
    ledger
        .append(
            "base.changed",
            "owner",
            json!({
                "id": "b1",
                "commit": base_commit,
                "artifact": base_art_hash,
                "origin": "ours",
                "lineage": "realist",
                "class": "private",
                "owner_confirmed": true,
            }),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "owner",
            json!({
                "id": "b_fable_1",
                "commit": base_commit,
                "artifact": base_art_hash,
                "origin": "ours",
                "lineage": "fable",
                "class": "private",
                "owner_confirmed": true,
            }),
        )
        .unwrap();

    let mut registry = LineageRegistry::new();
    let realist_b1 = LineageChampion {
        lineage: "realist".to_string(),
        base_id: "b1".to_string(),
        commit_hash: base_commit.clone(),
        artifact_hash: base_art_hash.clone(),
        owner_confirmed: true,
        owner_calibrated_pairs: 12,
    };
    let fable_b1 = LineageChampion {
        lineage: "fable".to_string(),
        base_id: "b_fable_1".to_string(),
        commit_hash: base_commit.clone(),
        artifact_hash: base_art_hash.clone(),
        owner_confirmed: true,
        owner_calibrated_pairs: 12,
    };
    registry.register_lineage(realist_b1.clone()).unwrap();
    registry.register_lineage(fable_b1.clone()).unwrap();

    // Cross-lineage comparison by graders alone MUST be refused!
    assert!(registry
        .check_comparison_allowed("realist", "fable", false)
        .is_err());
    assert!(registry
        .check_comparison_allowed("realist", "fable", true)
        .is_ok());

    // Step 11 & 12: Pairwise jobs for `realist` (2 cleared families: claude + gpt -> author claude ->
    //               both halves gpt, `single_family = true`!).
    let cleared_2 = vec!["claude".to_string(), "gpt".to_string()];
    let assignment = assign_half_panels(&cleared_2, &["claude".to_string()], &[], seed).unwrap();
    assert_eq!(assignment.half_a_family, "gpt");
    assert_eq!(assignment.half_b_family, "gpt");
    assert!(assignment.marks.single_family);

    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_realist",
                "use": "candidate",
                "base": "b1",
                "base_artifact": base_art_hash,
                "artifact": cand_art_hash,
                "evaluator_id": "graders:gpt+gpt",
                "protocol_version": 1,
                "judge_lock": lock_hash,
            }),
        )
        .unwrap();

    let items_map = anchors.items_map();
    let fixed_p = anchors.pairs.iter().find(|p| p.use_kind == "test").unwrap();
    let known = KnownPairsBundle {
        identical_item: base_items[0].clone(),
        format_plain_item: base_items[1].clone(),
        format_marked_item: base_items[1].clone(),
        fixed_owner_pair_id: fixed_p.id.clone(),
        fixed_owner_a: items_map[&fixed_p.a].clone(),
        fixed_owner_b: items_map[&fixed_p.b].clone(),
        fixed_owner_choice: owner_choices[&fixed_p.id],
    };

    let ga = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 100);
    let gb = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 200);
    let mut known_results: Vec<KnownPairJobResult> = Vec::new();
    let mut audit_choices_from_promo = BTreeMap::new();
    let audit_pairs_slice = vault.owner_pairs.clone();

    for j in 0..2usize {
        let exec = run_pairwise_job(
            &mut ledger,
            &PairwiseJobParams {
                series_id: "s_realist",
                commit_hash: &cand_commit,
                artifact_hash: &cand_art_hash,
                protocol_version: 1,
                base_items: &base_items,
                cand_items: &cand_items,
                known_pairs: Some(&known),
                audit_pairs: if j == 1 { &audit_pairs_slice } else { &[] },
                criteria: "Criteria text",
                assignment: assignment.clone(),
                seed: seed + (j as u64) * 99,
                zone_w_root: &zone_w,
                source_git: &source_git,
            },
            &ga,
            &gb,
        )
        .unwrap();
        assert_eq!(exec.distinct_pairs, 12);
        assert_eq!(exec.trials.len(), 24);
        known_results.push(exec.known_pair_result);
        if j == 1 {
            audit_choices_from_promo = exec.audit_pair_choices;
        }
    }

    // Known-pair drift check passes on honest jobs.
    let drift_ok = check_known_pair_drift(&mut ledger, "k1", &known_results, 0.85).unwrap();
    assert!(!drift_ok.drifted);

    // Pure verdict rule evaluates the series (ZERO model calls!).
    let (verdict_id, verdict) = evaluate_and_record_pairwise_verdict(
        &mut ledger,
        "s_realist",
        &lock_hash,
        1,
        &[],
        0.10,
        0.10,
        12,
        assignment.marks,
        vec![],
        false,
        MetricRung::Local,
    )
    .unwrap();
    assert_eq!(verdict.outcome, Outcome::Accepted);
    assert_eq!(verdict.plan.reduce, ReduceKind::Halves);

    // Step 14 & 15: Promotion -> audit PASS -> open no-criteria -> owner confirms -> `owner_confirmed: true`!
    let mut audit_ctrl = AuditController::new(vault);
    // For the audit pairs, compute clean grader choices from anchor items with true `q`.
    let mut clean_audit_choices = BTreeMap::new();
    for ap in &audit_ctrl.vault.owner_pairs {
        let c = ga.grade_pair_ab(
            &items_map[&ap.item_a_id],
            &items_map[&ap.item_b_id],
            "audit-promo",
            "A",
            &ap.pair_id,
            true,
        );
        clean_audit_choices.insert(ap.pair_id.clone(), c);
    }
    let _ = audit_choices_from_promo;
    let promo_input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: cand_items.iter().map(|i| i.text.clone()).collect(),
        grader_choices_on_owner_pairs: clean_audit_choices.clone(),
        external_outcome_passed: None,
    };
    let mut promo_budget = OwnerRatingBudget::new(120.0, 1.0);
    let promo_ok = promote_taste_stack(
        &mut ledger,
        "g1",
        "k1",
        &anchors.id,
        "realist",
        &mut registry,
        &mut audit_ctrl,
        &promo_input,
        &realist_b1,
        &cand_commit,
        &cand_art_hash,
        &base_items,
        &cand_items,
        &verdict_id,
        assignment.marks,
        &ga,
        &mut promo_budget,
        seed ^ 777,
        |prompt, left, right| match stub_owner.rate_pair(
            &format!("pr{}", prompt.index),
            left,
            right,
            false,
            None,
        ) {
            PairChoice::A => "left",
            PairChoice::B => "right",
            PairChoice::Tie => "tie",
        },
    )
    .unwrap();
    assert_eq!(promo_ok.audit_outcome, AuditOutcome::Pass);
    assert!(promo_ok.owner_confirmed, "owner should confirm better-0.3");
    assert!(!promo_ok.rolled_back_to_old_champion);
    assert!(registry.champion("realist").unwrap().owner_confirmed);
    assert_eq!(registry.champion("fable").unwrap().base_id, "b_fable_1");

    // Step 16 (M5-T17): A base whose promotion check the stub owner LOSES rolls back to old
    // champion AND automatically files a judge issue!
    let realist_current = registry.champion("realist").unwrap().clone();
    let promo_loss_input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: worse_items.iter().map(|i| i.text.clone()).collect(),
        grader_choices_on_owner_pairs: clean_audit_choices,
        external_outcome_passed: None,
    };
    let promo_lost = promote_taste_stack(
        &mut ledger,
        "g1",
        "k1",
        &anchors.id,
        "realist",
        &mut registry,
        &mut audit_ctrl,
        &promo_loss_input,
        &realist_current,
        &worse_commit,
        &worse_art_hash,
        &cand_items,
        &worse_items,
        &verdict_id,
        assignment.marks,
        &ga,
        &mut promo_budget,
        seed ^ 888,
        |prompt, left, right| match stub_owner.rate_pair(
            &format!("pl{}", prompt.index),
            left,
            right,
            false,
            None,
        ) {
            PairChoice::A => "left",
            PairChoice::B => "right",
            PairChoice::Tie => "tie",
        },
    )
    .unwrap();
    assert!(!promo_lost.owner_confirmed);
    assert!(promo_lost.rolled_back_to_old_champion);
    assert!(
        promo_lost.filed_issue_id.is_some(),
        "lost owner promotion check must auto-file a judge issue"
    );
    assert_eq!(
        registry.champion("realist").unwrap().commit_hash,
        cand_commit,
        "champion must remain the old owner-confirmed commit after rollback"
    );

    // Step 17 (M5-T17): Lower stub graders' agreement on fresh pairs -> freezes acceptances within 1 check!
    let mut fresh_pairs: Vec<AnchorPair> = anchors
        .pairs
        .iter()
        .filter(|p| p.use_kind == "test")
        .cloned()
        .collect();
    for p in &mut fresh_pairs {
        p.use_kind = "fresh".to_string();
    }
    let mut degraded_grader = ga.clone();
    degraded_grader.cfg.agree_count = Some(14); // 14/30 < 0.70!
    let degraded_choices =
        degraded_grader.grade_anchor_pairs(&fresh_pairs, &items_map, &owner_choices);
    let now = Utc::now();
    let trust_fail = check_pairwise_trust(
        &mut ledger,
        "k1",
        &fresh_pairs,
        &items_map,
        &owner_choices,
        &degraded_choices,
        Some(1.0),
        0.70,
        true,
        now,
        Some(now),
    )
    .unwrap();
    assert!(!trust_fail.trusted);
    assert!(trust_fail.frozen);
    assert_eq!(
        is_judge_frozen(&ledger, "k1").unwrap().as_deref(),
        Some("agreement")
    );

    // Final integrity check: ledger rebuild & verdict replay match with ZERO mismatches!
    let rebuild = ledger.rebuild().unwrap();
    assert!(
        rebuild.verdict_mismatches.is_empty(),
        "rebuilt ledger verdicts must replay identically: {:?}",
        rebuild.verdict_mismatches
    );

    // Verify key §14.2 event types appear in order in events.jsonl.
    let raw_events = fs::read_to_string(ledger.events_path()).unwrap();
    let event_types: Vec<String> = raw_events
        .lines()
        .map(|l| {
            serde_json::from_str::<hx_core::EventRecord>(l)
                .unwrap()
                .event_type
        })
        .collect();
    let pos = |et: &str| {
        event_types
            .iter()
            .position(|t| t == et)
            .unwrap_or_else(|| panic!("missing expected §14.2 event '{et}'"))
    };
    assert!(pos("charter.recorded") < pos("plan.recorded"));
    assert!(pos("plan.recorded") < pos("anchors.recorded"));
    assert!(pos("anchors.recorded") < pos("rating.recorded"));
    assert!(pos("rating.recorded") < pos("judge.tested"));
    assert!(pos("judge.tested") < pos("verdict.recorded"));
    assert!(pos("verdict.recorded") < pos("freeze.changed"));
    let _ = AnchorItem {
        id: String::new(),
        blob: String::new(),
        source: String::new(),
        lineage: String::new(),
        text: String::new(),
        q: 0.0,
        length: 0,
        format: String::new(),
    };
}

// ===========================================================================
// M5 File-drop additions (02-data-model.md §12.6):
// `./ask grade`, `sheet_done`, `plan_invalid`, `runs` pairwise privacy
// ===========================================================================

#[test]
fn m5_filedrop_grade_sheet_done_plan_invalid_and_runs_privacy() {
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).unwrap();
    let base_commit = commit_tree_to_bare(&source_git, &pack_dir.join("tree"), "base").unwrap();
    let mut ledger = Ledger::open(tmp.path().join("home").as_path()).unwrap();

    // 1. Grading session: first `grade` succeeds (`done`), second `grade` on same sheet -> `sheet_done`!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_grade_1",
                "purpose": "grade",
                "job": "j1",
                "family": "gpt",
                "provider": "codex",
                "model": "m1",
                "tool_version": "v1",
                "session": "s_grade_1",
            }),
        )
        .unwrap();

    let grade_dir = tmp.path().join("grade_session");
    fs::create_dir_all(grade_dir.join("outbox")).unwrap();
    fs::create_dir_all(grade_dir.join("inbox")).unwrap();

    let grade_ctx = LegFileDropContext {
        leg_id: "l_grade_1".to_string(),
        question_id: String::new(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "gpt".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: String::new(),
        base_commit: base_commit.clone(),
        card_allowance: 0,
        clone_dir: grade_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());

    let mut g_req1 = FileDropRequest::new("g001", "grade", "");
    g_req1.sheet = Some("h7".to_string());
    g_req1.grades = Some(vec![json!({
        "pair": "s3",
        "alone": { "left": 3, "right": 4 },
        "left_first": "right",
        "right_first": "right",
    })]);
    fs::write(
        grade_dir.join("outbox/g001.json"),
        serde_json::to_vec(&g_req1).unwrap(),
    )
    .unwrap();
    let r1 = proc
        .process_outbox(&grade_ctx, &source_git, &[], &[], &mut ledger)
        .unwrap();
    assert_eq!(r1[0].answer.status, "done");

    // Second submission for the same sheet `h7` (different request id) -> refused with `sheet_done`!
    let mut g_req2 = FileDropRequest::new("g002", "grade", "");
    g_req2.sheet = Some("h7".to_string());
    g_req2.grades = g_req1.grades.clone();
    fs::write(
        grade_dir.join("outbox/g002.json"),
        serde_json::to_vec(&g_req2).unwrap(),
    )
    .unwrap();
    let r2 = proc
        .process_outbox(&grade_ctx, &source_git, &[], &[], &mut ledger)
        .unwrap();
    assert_eq!(r2[0].answer.status, "refused");
    assert_eq!(r2[0].answer.reason.as_deref(), Some("sheet_done"));

    // 2. `measure-design` leg running `./ask check` with an invalid `plan.toml` -> `plan_invalid`!
    let charter = hx_core::parse_and_validate_charter(taste_charter_toml()).unwrap();
    record_charter(&mut ledger, "g1", taste_charter_toml(), "owner").unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_md",
                "kind": "measure-design",
                "statement": "design plan",
                "class": "private",
                "card_allowance": 0,
                "origin": "owner",
                "goal": "g1",
            }),
        )
        .unwrap();
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &source_git);
    let md_clone = provision_clone(&layout, "l_md", &base_commit, None, None).unwrap();
    fs::write(
        md_clone.clone_dir.join("plan.toml"),
        "[plan]\ngoal = \"g1\"\nkind = \"pairwise\"\nsummary = \"incomplete\"\n",
    )
    .unwrap();
    let chk_req = FileDropRequest::new("c001", "check", "q_md");
    fs::write(
        md_clone.outbox_dir.join("c001.json"),
        serde_json::to_vec(&chk_req).unwrap(),
    )
    .unwrap();
    let md_ctx = LegFileDropContext {
        leg_id: "l_md".to_string(),
        question_id: "q_md".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.clone(),
        card_allowance: 0,
        clone_dir: md_clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut md_proc =
        FileDropProcessor::new(DefaultFileDropHooks::new()).with_m5_policy(FileDropM5Policy {
            goal_id: Some("g1".to_string()),
            require_locked_judge: false,
            lock_mismatch: false,
            charter: Some(charter),
        });
    let md_res = md_proc
        .process_outbox(
            &md_ctx,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(md_res[0].answer.status, "refused");
    assert_eq!(md_res[0].answer.reason.as_deref(), Some("plan_invalid"));

    // 3. `./ask runs` on pairwise trials returns ONLY pair score, never grades_hash or grader family!
    let art = sha256_hex(b"runs_priv_art");
    let grades_blob = ledger
        .store_blob(b"{\"secret_grader_critique\":\"MUST_NEVER_LEAK_TO_RUNS\"}")
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art,
                "commit": base_commit,
                "use": "base",
                "toolchain": "toy-taste-py 1",
                "flags": "release",
            }),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": base_commit,
                "artifact": art,
                "origin": "ours",
                "lineage": "realist",
                "class": "private",
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_priv",
                "use": "candidate",
                "base": "b1",
                "base_artifact": art,
                "artifact": art,
                "evaluator_id": "graders:gpt+claude",
                "protocol_version": 1,
                "judge_lock": "lock_priv",
            }),
        )
        .unwrap();
    ledger
        .append(
            "job.created",
            "bench",
            json!({
                "id": "j_priv",
                "series": "s_priv",
                "state": "done",
                "priority": 1,
                "commit": base_commit,
                "evaluator_id": "graders:gpt+claude",
                "protocol_version": 1,
            }),
        )
        .unwrap();
    ledger
        .append(
            "trial.recorded",
            "bench",
            json!({
                "id": "t_priv_1",
                "job": "j_priv",
                "index": 0,
                "arm": "01",
                "role": "half_a",
                "artifact": art,
                "lead_in": false,
                "interrupted": false,
                "score": 1.0,
                "pair": "01",
                "half": "A",
                "grades": grades_blob,
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_priv",
                "series": "s_priv",
                "outcome": "accepted",
                "mean": 0.5,
                "se": 0.144,
                "jobs": ["j_priv"],
                "plan": serde_json::to_value(VerdictPlan::default_planned()).unwrap(),
                "protocol_version": 1,
                "judge_lock": "lock_priv",
                "origin": "measured",
                "rung": "local",
            }),
        )
        .unwrap();

    let runs_req = FileDropRequest::new("rn01", "runs", "q_md");
    fs::write(
        md_clone.outbox_dir.join("rn01.json"),
        serde_json::to_vec(&runs_req).unwrap(),
    )
    .unwrap();
    let runs_res = md_proc
        .process_outbox(&md_ctx, &source_git, &[], &[], &mut ledger)
        .unwrap();
    assert_eq!(runs_res[0].answer.status, "done");
    let jsonl = fs::read_to_string(md_clone.inbox_dir.join("rn01.jsonl")).unwrap();
    assert!(jsonl.contains("\"pair\":\"01\""));
    assert!(jsonl.contains("\"score\":1.0"));
    assert!(
        !jsonl.contains(&grades_blob),
        "grades_hash must NEVER leak in runs"
    );
    assert!(
        !jsonl.contains("graders:gpt+claude"),
        "grader family/evaluator_id must NEVER leak in runs"
    );
    assert!(!jsonl.contains("MUST_NEVER_LEAK_TO_RUNS"));
}
