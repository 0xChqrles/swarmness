//! M4 acceptance test suite (`hx test m4`, M4-T01 and M4-T02).
//!
//! - `M4-T01`: runs toy/stub E1..E6 experiments through `ExperimentRunner` & `TwoSidesRace`,
//!   verifies plan stamps strictly precede first leg/job, plan edits after start are refused,
//!   every experiment reaches its written end (or E4 is dropped with reason when relay wins E2),
//!   default mode matches E2's decision, and unsupported components are switched off.
//! - `M4-T02`: verifies `packs/sim` passes all 9 pack conformance checks (`hx test pack`) and
//!   completes an `account` (ceiling) -> `build` (deterministic zero-spread `accepted`) ->
//!   cross-family takeover (`claude` -> `gpt`) workflow with zero core changes!

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use tempfile::TempDir;

use hx_bench::bench::{BenchService, MeasureRequest, MeasureSeriesResult};
use hx_bench::common::BuildUse;
use hx_bench::eval_agent::EvalAgent;
use hx_bench::experiments::{
    apply_experiment_decisions, load_harness_mode_config, verify_experiment_audit, ArmObservation,
    ComponentDecision, DecisionRule, DefaultMode, ExperimentDecisionInputs, ExperimentPlan,
    ExperimentRunner, ExperimentState, SlotWork, TwoSidesBlockSchedule, TwoSidesRace,
    TwoSidesRaceConfig,
};
use hx_bench::worker_zone::{
    create_leg_clone, seed_bare_repo_from_tree, snapshot_and_commit, SnapshotCause,
    SnapshotOutcome, WorkerZoneLayout,
};
use hx_core::{run_pack_conformance, Ledger, Pack};
use hx_judge::Outcome;

use crate::m0_tests::{find_hx_eval_binary, TestResult, TestStatus};

/// Canonical M4 acceptance test IDs (`docs/milestones/M4.md`).
pub const M4_TEST_IDS: &[&str] = &["M4-T01", "M4-T02"];

/// Deterministic fixed seed printed by M4-T01.
pub const M4_T01_SEED: u64 = 0x57A2_0004_0001;

#[derive(Debug, Clone)]
pub struct M4RunOptions {
    pub sim_pack_dir: PathBuf,
    pub hx_eval_bin: Option<PathBuf>,
}

/// Runs M4 acceptance tests (`M4-T01`, `M4-T02`), or a selected single test.
pub fn run_m4_suite(
    selected_id: Option<&str>,
    opts: &M4RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let ids: Vec<&str> = match selected_id {
        None => M4_TEST_IDS.to_vec(),
        Some(sel) => {
            let matched: Vec<&str> = M4_TEST_IDS
                .iter()
                .copied()
                .filter(|id| *id == sel || id.starts_with(sel))
                .collect();
            if matched.is_empty() {
                return Err(format!(
                    "unknown M4 test id or prefix '{sel}': expected one of {}",
                    M4_TEST_IDS.join(", ")
                ));
            }
            matched
        }
    };

    let mut results = Vec::new();
    for id in ids {
        let res = match id {
            "M4-T01" => wrap(id, run_m4_t01()),
            "M4-T02" => wrap(id, run_m4_t02(opts)),
            _ => unreachable!(),
        };
        results.push(res);
    }
    Ok(results)
}

fn wrap(id: &str, outcome: std::result::Result<String, String>) -> TestResult {
    match outcome {
        Ok(reason) => TestResult {
            id: id.to_string(),
            status: TestStatus::Pass,
            reason,
        },
        Err(reason) => TestResult {
            id: id.to_string(),
            status: TestStatus::Fail,
            reason,
        },
    }
}

// ---------------------------------------------------------------------------
// M4-T01: The experiments decide (E1..E6, plan-before-job, E2 race, M4-04)
// ---------------------------------------------------------------------------

fn run_m4_t01() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let main_home = tmp.path().join("ledger-main");
    let mut ledger = Ledger::open(&main_home).map_err(|e| format!("open ledger: {e}"))?;
    let mut runner = ExperimentRunner::new();

    // -----------------------------------------------------------------------
    // E1: Which family yields most here? (Seeded assignment across claude/gpt)
    // -----------------------------------------------------------------------
    let e1_plan = ExperimentPlan {
        id: "E1".to_string(),
        question: "Which family yields most confirmed gain per card job?".to_string(),
        arms: vec!["claude".to_string(), "gpt".to_string()],
        size: 6,
        decision_rule_text: "Highest confirmed gain per card job sets routing and E2 control"
            .to_string(),
        decision_rule: DecisionRule::BestFamilyByCardJob,
        seed: M4_T01_SEED,
        component: None,
    };
    let e1_planned = runner
        .plan_experiment(&mut ledger, e1_plan.clone(), "owner")
        .map_err(|e| format!("plan E1: {e}"))?;
    let e1_units: Vec<String> = (1..=6).map(|i| format!("q-e1-{i}")).collect();
    let e1_assigned = runner
        .start_with_seeded_assignment(&mut ledger, "E1", &e1_units, "supervisor")
        .map_err(|e| format!("start E1: {e}"))?;
    if e1_assigned.running_seq <= e1_planned.planned_seq {
        return Err("E1 running_seq not strictly after planned_seq".to_string());
    }
    if e1_assigned.counts_by_arm["claude"] != 3 || e1_assigned.counts_by_arm["gpt"] != 3 {
        return Err(format!(
            "E1 queue share not equal: {:?}",
            e1_assigned.counts_by_arm
        ));
    }

    // Rule 1 check: editing E1's plan once `running` MUST be refused!
    let mut mutated_e1 = e1_plan;
    mutated_e1.size = 12;
    if runner.edit_plan(&mut ledger, mutated_e1, "owner").is_ok() {
        return Err("Rule 1 violated: plan edit after running was accepted".to_string());
    }

    for a in &e1_assigned.assignments {
        let gain = if a.arm == "claude" { 0.90 } else { 0.55 };
        runner
            .record_observation(
                "E1",
                ArmObservation {
                    unit_id: a.unit_id.clone(),
                    arm: a.arm.clone(),
                    outcome: Outcome::Accepted,
                    measured_gain: gain,
                    card_jobs: 2,
                    unused_slots: 0,
                    card_hours: 1.0,
                    quota_pct: 4.0,
                    distinct_mechanisms: vec![format!("mech-{}", a.unit_id)],
                    adviser_token_share: None,
                    record_id: Some(format!("v-{}", a.unit_id)),
                },
            )
            .map_err(|e| format!("E1 obs: {e}"))?;
    }
    let e1_rep = runner
        .conclude_experiment(&mut ledger, "E1", "supervisor")
        .map_err(|e| format!("conclude E1: {e}"))?;
    if e1_rep.decision != "claude" {
        return Err(format!("E1 expected 'claude', got '{}'", e1_rep.decision));
    }

    // -----------------------------------------------------------------------
    // E2: Swarm vs single restarting relay on 1 card (3 blocks, isolated ledgers)
    //     Scenario: swarm wins block 0, ties block 1 & block 2 -> relay wins default (tie goes to relay!)
    // -----------------------------------------------------------------------
    let e2_plan = ExperimentPlan {
        id: "E2".to_string(),
        question: "Does the swarm beat one restarting relay on equal card slots?".to_string(),
        arms: vec!["swarm".to_string(), "relay".to_string()],
        size: 3,
        decision_rule_text: "Swarm must win >= 2 of 3 blocks and lose 0; otherwise relay"
            .to_string(),
        decision_rule: DecisionRule::TwoOfThreeBlocksNoLoss,
        seed: M4_T01_SEED + 1,
        component: Some("swarm_mode".to_string()),
    };
    runner
        .plan_experiment(&mut ledger, e2_plan, "owner")
        .map_err(|e| format!("plan E2: {e}"))?;
    runner
        .start_running(
            &mut ledger,
            "E2",
            json!({
                "control_family": e1_rep.decision,
                "blocks": 3,
                "slot_policy": "strict_alternating",
            }),
            "supervisor",
        )
        .map_err(|e| format!("start E2: {e}"))?;

    let mut race = TwoSidesRace::open(TwoSidesRaceConfig {
        swarm_home: tmp.path().join("e2-swarm"),
        relay_home: tmp.path().join("e2-relay"),
        champion_commit: "1".repeat(40),
        champion_artifact: "2".repeat(64),
        champion_score: 1500.0,
        control_family: e1_rep.decision.clone(),
        job_error: 0.25,
        smallest_gain: 0.3,
        seed: M4_T01_SEED + 1,
    })
    .map_err(|e| format!("open TwoSidesRace: {e}"))?;

    let block_swarm_win = TwoSidesBlockSchedule {
        slots_per_side: 2,
        swarm_slots: vec![
            SlotWork::MeasureCandidate {
                candidate_label: "sw-a".to_string(),
                true_gain: 1.2,
                accepted: true,
                card_hours: 1.0,
                quota_pct: 6.0,
                mechanism: Some("m-sw-a".to_string()),
            },
            SlotWork::IdleNullRun {
                card_hours: 0.25,
                quota_pct: 0.0,
            },
        ],
        relay_slots: vec![
            SlotWork::MeasureCandidate {
                candidate_label: "rl-a".to_string(),
                true_gain: 0.3,
                accepted: true,
                card_hours: 1.0,
                quota_pct: 2.0,
                mechanism: Some("m-rl-a".to_string()),
            },
            SlotWork::IdleNullRun {
                card_hours: 0.25,
                quota_pct: 0.0,
            },
        ],
        race_job_noise: vec![],
    };
    let block_tie = TwoSidesBlockSchedule {
        slots_per_side: 2,
        swarm_slots: vec![
            SlotWork::MeasureCandidate {
                candidate_label: "sw-t".to_string(),
                true_gain: 0.5,
                accepted: true,
                card_hours: 1.0,
                quota_pct: 5.0,
                mechanism: Some("m-tie".to_string()),
            },
            SlotWork::IdleNullRun {
                card_hours: 0.25,
                quota_pct: 0.0,
            },
        ],
        relay_slots: vec![
            SlotWork::MeasureCandidate {
                candidate_label: "rl-t".to_string(),
                true_gain: 0.5,
                accepted: true,
                card_hours: 1.0,
                quota_pct: 2.0,
                mechanism: Some("m-tie".to_string()),
            },
            SlotWork::IdleNullRun {
                card_hours: 0.25,
                quota_pct: 0.0,
            },
        ],
        race_job_noise: vec![],
    };

    let race_report = race
        .run_blocks(&[block_swarm_win.clone(), block_tie.clone(), block_tie])
        .map_err(|e| format!("run E2 blocks: {e}"))?;

    if !race_report.ledgers_isolated || !race_report.strict_alternation_all_blocks {
        return Err("E2 failed ledger isolation or strict alternating slots".to_string());
    }
    if race_report.swarm_totals.unused_slots != 3 || race_report.relay_totals.unused_slots != 3 {
        return Err(format!(
            "E2 expected 3 unused slots per side, got swarm={} relay={}",
            race_report.swarm_totals.unused_slots, race_report.relay_totals.unused_slots
        ));
    }
    if race_report.default_mode != DefaultMode::Relay {
        return Err(format!(
            "E2 tie rule failed: swarm won 1/3 blocks, expected DefaultMode::Relay, got {:?}",
            race_report.default_mode
        ));
    }

    let e2_rep = runner
        .conclude_e2_from_race(&mut ledger, "E2", &race_report, "supervisor")
        .map_err(|e| format!("conclude E2: {e}"))?;

    // Also verify the symmetric 2-of-3 win case (0 losses) gives DefaultMode::Swarm!
    let mut swarm_win_race = TwoSidesRace::open(TwoSidesRaceConfig {
        swarm_home: tmp.path().join("e2-check-swarm"),
        relay_home: tmp.path().join("e2-check-relay"),
        champion_commit: "1".repeat(40),
        champion_artifact: "2".repeat(64),
        champion_score: 1500.0,
        control_family: e1_rep.decision.clone(),
        job_error: 0.25,
        smallest_gain: 0.3,
        seed: M4_T01_SEED + 100,
    })
    .map_err(|e| format!("open swarm-win race: {e}"))?;
    let sw_rep = swarm_win_race
        .run_blocks(&[
            block_swarm_win.clone(),
            block_swarm_win,
            TwoSidesBlockSchedule {
                slots_per_side: 1,
                swarm_slots: vec![SlotWork::IdleNullRun {
                    card_hours: 0.25,
                    quota_pct: 0.0,
                }],
                relay_slots: vec![SlotWork::IdleNullRun {
                    card_hours: 0.25,
                    quota_pct: 0.0,
                }],
                race_job_noise: vec![],
            },
        ])
        .map_err(|e| format!("run swarm-win check: {e}"))?;
    if sw_rep.default_mode != DefaultMode::Swarm || sw_rep.swarm_wins != 2 || sw_rep.relay_wins != 0
    {
        return Err(format!(
            "E2 2/3-win check failed: mode={:?} wins={} losses={}",
            sw_rep.default_mode, sw_rep.swarm_wins, sw_rep.relay_wins
        ));
    }

    // -----------------------------------------------------------------------
    // E3: Fact page vs clean code only (Keep if no worse -> KEEP)
    // -----------------------------------------------------------------------
    let e3_plan = ExperimentPlan {
        id: "E3".to_string(),
        question: "A page of measured facts, or clean code only?".to_string(),
        arms: vec!["fact_page".to_string(), "clean_code".to_string()],
        size: 4,
        decision_rule_text: "Keep fact page if confirmed gain/job is no worse than clean code"
            .to_string(),
        decision_rule: DecisionRule::KeepIfNoWorse {
            treatment_arm: "fact_page".to_string(),
            control_arm: "clean_code".to_string(),
            tolerance: 0.02,
        },
        seed: M4_T01_SEED + 2,
        component: Some("fact_page".to_string()),
    };
    runner
        .plan_experiment(&mut ledger, e3_plan, "owner")
        .map_err(|e| format!("plan E3: {e}"))?;
    let e3_ass = runner
        .start_with_seeded_assignment(
            &mut ledger,
            "E3",
            &["q3-1".into(), "q3-2".into(), "q3-3".into(), "q3-4".into()],
            "supervisor",
        )
        .map_err(|e| format!("start E3: {e}"))?;
    for a in &e3_ass.assignments {
        let gain = if a.arm == "fact_page" { 0.80 } else { 0.60 };
        runner
            .record_observation(
                "E3",
                ArmObservation {
                    unit_id: a.unit_id.clone(),
                    arm: a.arm.clone(),
                    outcome: Outcome::Accepted,
                    measured_gain: gain,
                    card_jobs: 2,
                    unused_slots: 0,
                    card_hours: 1.0,
                    quota_pct: 3.0,
                    distinct_mechanisms: vec![],
                    adviser_token_share: None,
                    record_id: None,
                },
            )
            .map_err(|e| format!("obs E3: {e}"))?;
    }
    let e3_rep = runner
        .conclude_experiment(&mut ledger, "E3", "supervisor")
        .map_err(|e| format!("conclude E3: {e}"))?;

    // -----------------------------------------------------------------------
    // E4: Two families vs two sessions of one -> DROPPED because relay won E2!
    // -----------------------------------------------------------------------
    let e4_plan = ExperimentPlan {
        id: "E4".to_string(),
        question: "Do two families beat two sessions of one?".to_string(),
        arms: vec!["two_families".to_string(), "one_family".to_string()],
        size: 4,
        decision_rule_text: "Confirmed gain decides mixing bet D26; dropped if relay wins E2"
            .to_string(),
        decision_rule: DecisionRule::RequireStrictlyBetter {
            treatment_arm: "two_families".to_string(),
            control_arm: "one_family".to_string(),
            min_margin: 0.05,
        },
        seed: M4_T01_SEED + 3,
        component: Some("multi_family_mixing".to_string()),
    };
    runner
        .plan_experiment(&mut ledger, e4_plan, "owner")
        .map_err(|e| format!("plan E4: {e}"))?;
    runner
        .drop_experiment(
            &mut ledger,
            "E4",
            "relay won E2; E4 has no object",
            "supervisor",
        )
        .map_err(|e| format!("drop E4: {e}"))?;

    // -----------------------------------------------------------------------
    // E5: Does pricing first pay? (Tie -> drops pricing-first per experiments.md)
    // -----------------------------------------------------------------------
    let e5_plan = ExperimentPlan {
        id: "E5".to_string(),
        question: "Does pricing first pay?".to_string(),
        arms: vec!["price_first".to_string(), "direct_build".to_string()],
        size: 4,
        decision_rule_text: "Tie drops pricing-first default of D12".to_string(),
        decision_rule: DecisionRule::RequireStrictlyBetter {
            treatment_arm: "price_first".to_string(),
            control_arm: "direct_build".to_string(),
            min_margin: 0.01,
        },
        seed: M4_T01_SEED + 4,
        component: Some("pricing_first".to_string()),
    };
    runner
        .plan_experiment(&mut ledger, e5_plan, "owner")
        .map_err(|e| format!("plan E5: {e}"))?;
    let e5_ass = runner
        .start_with_seeded_assignment(
            &mut ledger,
            "E5",
            &["q5-1".into(), "q5-2".into(), "q5-3".into(), "q5-4".into()],
            "supervisor",
        )
        .map_err(|e| format!("start E5: {e}"))?;
    for a in &e5_ass.assignments {
        // Equal confirmed gain per job (tie) -> drops pricing_first!
        runner
            .record_observation(
                "E5",
                ArmObservation {
                    unit_id: a.unit_id.clone(),
                    arm: a.arm.clone(),
                    outcome: Outcome::Accepted,
                    measured_gain: 0.60,
                    card_jobs: 2,
                    unused_slots: 0,
                    card_hours: 1.0,
                    quota_pct: 3.0,
                    distinct_mechanisms: vec![],
                    adviser_token_share: None,
                    record_id: None,
                },
            )
            .map_err(|e| format!("obs E5: {e}"))?;
    }
    let e5_rep = runner
        .conclude_experiment(&mut ledger, "E5", "supervisor")
        .map_err(|e| format!("conclude E5: {e}"))?;

    // -----------------------------------------------------------------------
    // E6: Stateless adviser? (Underperforms control -> NOT added / switched off)
    // -----------------------------------------------------------------------
    let e6_plan = ExperimentPlan {
        id: "E6".to_string(),
        question: "Does a stateless adviser improve question ranking?".to_string(),
        arms: vec!["rules_plus_adviser".to_string(), "rules_only".to_string()],
        size: 4,
        decision_rule_text: "Add stateless adviser only if strictly better by > 0.05/job"
            .to_string(),
        decision_rule: DecisionRule::RequireStrictlyBetter {
            treatment_arm: "rules_plus_adviser".to_string(),
            control_arm: "rules_only".to_string(),
            min_margin: 0.05,
        },
        seed: M4_T01_SEED + 5,
        component: Some("stateless_adviser".to_string()),
    };
    runner
        .plan_experiment(&mut ledger, e6_plan, "owner")
        .map_err(|e| format!("plan E6: {e}"))?;
    let e6_ass = runner
        .start_with_seeded_assignment(
            &mut ledger,
            "E6",
            &["q6-1".into(), "q6-2".into(), "q6-3".into(), "q6-4".into()],
            "supervisor",
        )
        .map_err(|e| format!("start E6: {e}"))?;
    for a in &e6_ass.assignments {
        let gain = if a.arm == "rules_plus_adviser" {
            0.50
        } else {
            0.55
        };
        runner
            .record_observation(
                "E6",
                ArmObservation {
                    unit_id: a.unit_id.clone(),
                    arm: a.arm.clone(),
                    outcome: Outcome::Accepted,
                    measured_gain: gain,
                    card_jobs: 2,
                    unused_slots: 0,
                    card_hours: 1.0,
                    quota_pct: 3.0,
                    distinct_mechanisms: vec![],
                    adviser_token_share: if a.arm == "rules_plus_adviser" {
                        Some(0.006)
                    } else {
                        Some(0.0)
                    },
                    record_id: None,
                },
            )
            .map_err(|e| format!("obs E6: {e}"))?;
    }
    let e6_rep = runner
        .conclude_experiment(&mut ledger, "E6", "supervisor")
        .map_err(|e| format!("conclude E6: {e}"))?;

    // -----------------------------------------------------------------------
    // M4-04: Apply all decisions & audit E1..E6 in the ledger!
    // -----------------------------------------------------------------------
    let cfg = apply_experiment_decisions(
        &mut ledger,
        &ExperimentDecisionInputs {
            e1_best_family: e1_rep.decision.clone(),
            e2_default_mode: race_report.default_mode,
            e3_fact_page: ComponentDecision {
                component: "fact_page".to_string(),
                experiment_id: "E3".to_string(),
                enabled: e3_rep.decision_supported,
                decision: e3_rep.decision.clone(),
                justification: e3_rep.decision_reason.clone(),
            },
            e4_multi_family_mixing: ComponentDecision {
                component: "multi_family_mixing".to_string(),
                experiment_id: "E4".to_string(),
                enabled: false,
                decision: "dropped".to_string(),
                justification: "relay won E2; E4 dropped".to_string(),
            },
            e5_pricing_first: ComponentDecision {
                component: "pricing_first".to_string(),
                experiment_id: "E5".to_string(),
                enabled: e5_rep.decision_supported,
                decision: e5_rep.decision.clone(),
                justification: e5_rep.decision_reason.clone(),
            },
            e6_stateless_adviser: ComponentDecision {
                component: "stateless_adviser".to_string(),
                experiment_id: "E6".to_string(),
                enabled: e6_rep.decision_supported,
                decision: e6_rep.decision.clone(),
                justification: e6_rep.decision_reason.clone(),
            },
        },
        "owner",
    )
    .map_err(|e| format!("apply_experiment_decisions: {e}"))?;

    // Audit every experiment E1..E6 directly from events.jsonl!
    for exp_id in ["E1", "E2", "E3", "E4", "E5", "E6"] {
        let audit =
            verify_experiment_audit(&ledger, exp_id).map_err(|e| format!("audit {exp_id}: {e}"))?;
        if !audit.plan_before_first_activity {
            return Err(format!(
                "{exp_id}: plan was not stamped before first leg/job"
            ));
        }
        if !audit.plan_immutable_after_running {
            return Err(format!("{exp_id}: plan changed after running"));
        }
        match exp_id {
            "E4" => {
                if audit.state != ExperimentState::Dropped
                    || audit.drop_reason.as_deref().unwrap_or("").is_empty()
                {
                    return Err(format!("E4 expected dropped with reason, got {:?}", audit));
                }
            }
            _ => {
                if audit.state != ExperimentState::Ended
                    || audit.decision.is_none()
                    || audit.result_blob_hash.is_none()
                {
                    return Err(format!("{exp_id} did not reach ended state: {:?}", audit));
                }
            }
        }
    }

    let loaded = load_harness_mode_config(&ledger)
        .map_err(|e| format!("load_harness_mode_config: {e}"))?
        .ok_or("missing harness_mode_config in ledger")?;
    if loaded.default_mode != race_report.default_mode || loaded.default_mode != cfg.default_mode {
        return Err("loaded default_mode does not match E2 decision".to_string());
    }
    if !loaded.components["fact_page"].enabled
        || loaded.components["multi_family_mixing"].enabled
        || loaded.components["pricing_first"].enabled
        || loaded.components["stateless_adviser"].enabled
    {
        return Err(format!(
            "component switches mismatch: {:?}",
            loaded.components
        ));
    }

    Ok(format!(
        "E1..E6 audited (seed=0x{:x}, all plans stamped before start, edit-after-start refused, E2={} [2/3 swarm win also verified], E4 dropped with reason, unsupported components off)",
        M4_T01_SEED,
        e2_rep.decision
    ))
}

// ---------------------------------------------------------------------------
// M4-T02: A second pack (`packs/sim`, deterministic, zero core changes)
// ---------------------------------------------------------------------------

fn commit_sim_program(
    repo: &Path,
    parent_commit: &str,
    program_json: &str,
    msg: &str,
) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let wt = tmp.path().join("wt");
    let clone = Command::new("git")
        .args(["clone", repo.to_str().unwrap(), wt.to_str().unwrap()])
        .output()
        .map_err(|e| format!("git clone: {e}"))?;
    if !clone.status.success() {
        return Err(format!(
            "git clone failed: {}",
            String::from_utf8_lossy(&clone.stderr)
        ));
    }
    let co = Command::new("git")
        .arg("-C")
        .arg(&wt)
        .args(["checkout", "-b", "work", parent_commit])
        .output()
        .map_err(|e| format!("git checkout: {e}"))?;
    if !co.status.success() {
        return Err(format!(
            "git checkout failed: {}",
            String::from_utf8_lossy(&co.stderr)
        ));
    }
    fs::write(wt.join("vm/program.json"), program_json).map_err(|e| e.to_string())?;

    for args in [
        vec!["config", "user.name", "hx-test"],
        vec!["config", "user.email", "hx-test@local"],
        vec!["add", "vm/program.json"],
        vec!["commit", "-m", msg],
    ] {
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(&args)
            .output()
            .map_err(|e| format!("git {:?}: {e}", args))?;
        if !out.status.success() {
            return Err(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let rev = Command::new("git")
        .arg("-C")
        .arg(&wt)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("rev-parse: {e}"))?;
    let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();

    let push = Command::new("git")
        .arg("-C")
        .arg(&wt)
        .args([
            "push",
            "origin",
            &format!("HEAD:refs/heads/c-{}", &sha[..8]),
        ])
        .output()
        .map_err(|e| format!("git push: {e}"))?;
    if !push.status.success() {
        return Err(format!(
            "git push failed: {}",
            String::from_utf8_lossy(&push.stderr)
        ));
    }
    Ok(sha)
}

fn run_m4_t02(opts: &M4RunOptions) -> std::result::Result<String, String> {
    // 1. Conformance check on `packs/sim` (all 9 checks must pass!).
    let conf = run_pack_conformance(&opts.sim_pack_dir)
        .map_err(|e| format!("run_pack_conformance(packs/sim): {e}"))?;
    if !conf.passed {
        let failures: Vec<String> = conf
            .checks
            .iter()
            .filter(|c| c.status != hx_core::CheckStatus::Pass)
            .map(|c| format!("{}={:?}({})", c.name, c.status, c.detail))
            .collect();
        return Err(format!(
            "packs/sim failed conformance: {}",
            failures.join("; ")
        ));
    }

    let pack = Pack::load(&opts.sim_pack_dir, None).map_err(|e| format!("load sim pack: {e}"))?;
    if pack.manifest.verdict.planned_job_error != 0.0 {
        return Err("packs/sim must have planned_job_error = 0.0 (deterministic)".to_string());
    }

    // 2. Seed isolated repo, home, eval, and worker zone from `packs/sim/tree`.
    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let root = tmp.path();
    let home = root.join("home");
    let work = root.join("work");
    let repo = root.join("source.git");
    let eval_root = root.join("eval");
    fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    fs::create_dir_all(&eval_root).map_err(|e| e.to_string())?;

    let base_commit = seed_bare_repo_from_tree(&repo, &pack.source_dir, "simvm base")
        .map_err(|e| format!("seed bare repo: {e}"))?;

    let mut eval_agent =
        EvalAgent::new(&eval_root, "eval-sim-1").map_err(|e| format!("EvalAgent: {e}"))?;
    if let Some(bin) = opts.hx_eval_bin.clone().or_else(find_hx_eval_binary) {
        eval_agent = eval_agent.with_eval_binary(bin);
    }

    let mut bench = BenchService::open(&home, &opts.sim_pack_dir, &repo)
        .map_err(|e| format!("BenchService::open(sim): {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base(sim): {e}"))?;

    // 3. `account` question -> ceiling arm removing MUL work -> priced with zero spread!
    let ceiling_json =
        fs::read_to_string(opts.sim_pack_dir.join("variants/ceiling/vm/program.json"))
            .map_err(|e| format!("read ceiling variant: {e}"))?;
    let ceiling_commit = commit_sim_program(&repo, &base_commit, &ceiling_json, "sim ceiling")?;

    let ceiling_res = bench
        .measure_to_verdict(
            MeasureRequest {
                commit_hash: ceiling_commit.clone(),
                base_commit: base_commit.clone(),
                base_artifact: base_art.hash.clone(),
                base_expected_path: base_art.expected_path.clone(),
                use_kind: BuildUse::Ceiling,
                priority: 4,
                evaluator_id: "eval-sim-1".to_string(),
                switch: None,
                force_check: false,
                removes: Some("alu_mul".to_string()),
                blind_spot: None,
                trace_counter: None,
                question: Some("q1".to_string()),
                leg: None,
                device_file: None,
                foreign_pid_file: None,
                poll_interval_ms: 10,
            },
            &eval_agent,
        )
        .map_err(|e| format!("measure ceiling: {e}"))?;

    let ceiling_gain = match ceiling_res {
        MeasureSeriesResult::Ceiling { mean, se, .. } => {
            if mean <= 0.0 || se != 0.0 {
                return Err(format!(
                    "expected positive deterministic ceiling mean with se=0.0, got mean={mean}, se={se}"
                ));
            }
            mean
        }
        other => {
            return Err(format!("expected Ceiling result, got {:?}", other));
        }
    };

    // 4. `build` question + cross-family takeover (`claude` leg 1 partial snapshot -> `gpt` leg 2 finishes -> `accepted` verdict!)
    let zone = WorkerZoneLayout::new(&work, &repo);

    // Leg 1 (`claude`): starts from base, applies partial optimization (`fuse_xor_shift` only),
    // hits LIMIT, and its clone is snapshotted to a clean commit.
    let leg1_clone = create_leg_clone(&zone, "l1", &base_commit, None, Some("simvm leg 1 brief"))
        .map_err(|e| format!("clone l1: {e}"))?;
    let partial_prog = json!({
        "name": "simvm-baseline",
        "passes": [
            {"enabled": true, "kind": "fuse_xor_shift", "switch": "P_FUSE"}
        ],
        "setup_s": 1.0
    });
    fs::write(
        leg1_clone.clone_dir.join("vm/program.json"),
        serde_json::to_string_pretty(&partial_prog).unwrap() + "\n",
    )
    .map_err(|e| e.to_string())?;

    let snap1 = snapshot_and_commit(
        &repo,
        &leg1_clone.clone_dir,
        "l1",
        &base_commit,
        &pack.manifest.editable,
        SnapshotCause::End,
        None,
        None,
    )
    .map_err(|e| format!("snapshot l1: {e}"))?;
    let leg1_commit = match snap1 {
        SnapshotOutcome::Committed { commit, .. } => commit,
        other => return Err(format!("leg 1 snapshot failed: {:?}", other)),
    };

    // Record leg 1 (`claude`, end_class=LIMIT) in ledger, then leg 2 (`gpt`, succeeds=l1) takes over!
    let brief_hash = bench.ledger().store_blob(b"simvm build brief").unwrap();
    bench
        .ledger_mut()
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q2",
                "kind": "build",
                "statement": "Vectorize and fuse SimVM loop",
                "pool": "vector",
                "class": "private",
                "card_allowance": 8,
                "origin": "owner",
                "base": "b1",
            }),
        )
        .map_err(|e| format!("q2: {e}"))?;
    bench
        .ledger_mut()
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l1",
                "question": "q2",
                "family": "claude",
                "provider": "claude",
                "model": "claude-stub",
                "tool_version": "1.0",
                "base": "b1",
                "commit": base_commit,
                "brief": brief_hash,
            }),
        )
        .map_err(|e| format!("l1 start: {e}"))?;
    bench
        .ledger_mut()
        .append(
            "snapshot.committed",
            "runner",
            json!({"leg": "l1", "commit": leg1_commit}),
        )
        .map_err(|e| format!("l1 snap: {e}"))?;
    bench
        .ledger_mut()
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l1", "state": "lost", "end_class": "LIMIT", "commit": leg1_commit}),
        )
        .map_err(|e| format!("l1 end: {e}"))?;

    // Leg 2 (`gpt`, cross-family takeover): clones from leg 1's snapshot commit and adds `vectorize_4w`!
    let leg2_clone = create_leg_clone(
        &zone,
        "l2",
        &leg1_commit,
        None,
        Some("simvm takeover brief"),
    )
    .map_err(|e| format!("clone l2: {e}"))?;
    // Verify leg 2 sees leg 1's partial work (`P_FUSE`)!
    let l2_start_text = fs::read_to_string(leg2_clone.clone_dir.join("vm/program.json"))
        .map_err(|e| e.to_string())?;
    if !l2_start_text.contains("P_FUSE") {
        return Err(
            "cross-family takeover failed: leg 2 clone did not inherit leg 1 snapshot".to_string(),
        );
    }

    let optimized_json =
        fs::read_to_string(opts.sim_pack_dir.join("variants/optimized/vm/program.json"))
            .map_err(|e| format!("read optimized variant: {e}"))?;
    fs::write(
        leg2_clone.clone_dir.join("vm/program.json"),
        &optimized_json,
    )
    .map_err(|e| e.to_string())?;

    let snap2 = snapshot_and_commit(
        &repo,
        &leg2_clone.clone_dir,
        "l2",
        &leg1_commit,
        &pack.manifest.editable,
        SnapshotCause::Done,
        None,
        None,
    )
    .map_err(|e| format!("snapshot l2: {e}"))?;
    let leg2_commit = match snap2 {
        SnapshotOutcome::Committed { commit, .. } => commit,
        other => return Err(format!("leg 2 snapshot failed: {:?}", other)),
    };

    bench
        .ledger_mut()
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l2",
                "question": "q2",
                "family": "gpt",
                "provider": "codex",
                "model": "gpt-stub",
                "tool_version": "1.0",
                "base": "b1",
                "commit": leg1_commit,
                "brief": brief_hash,
                "succeeds": "l1",
            }),
        )
        .map_err(|e| format!("l2 start: {e}"))?;
    bench
        .ledger_mut()
        .append(
            "snapshot.committed",
            "runner",
            json!({"leg": "l2", "commit": leg2_commit}),
        )
        .map_err(|e| format!("l2 snap: {e}"))?;

    // Measure leg 2's commit on `packs/sim` -> deterministic zero-spread `accepted` verdict!
    let build_res = bench
        .measure_to_verdict(
            MeasureRequest {
                commit_hash: leg2_commit.clone(),
                base_commit: base_commit.clone(),
                base_artifact: base_art.hash.clone(),
                base_expected_path: base_art.expected_path.clone(),
                use_kind: BuildUse::Candidate,
                priority: 5,
                evaluator_id: "eval-sim-1".to_string(),
                switch: None,
                force_check: false,
                removes: None,
                blind_spot: None,
                trace_counter: None,
                question: Some("q2".to_string()),
                leg: Some("l2".to_string()),
                device_file: None,
                foreign_pid_file: None,
                poll_interval_ms: 10,
            },
            &eval_agent,
        )
        .map_err(|e| format!("measure candidate: {e}"))?;

    let (build_mean, build_se) = match build_res {
        MeasureSeriesResult::Candidate { final_verdict, .. } => {
            if final_verdict.verdict.outcome != Outcome::Accepted {
                return Err(format!(
                    "expected deterministic Accepted verdict, got {:?}",
                    final_verdict.verdict
                ));
            }
            let m = final_verdict.verdict.mean.unwrap_or(0.0);
            let s = final_verdict.verdict.se.unwrap_or(-1.0);
            if m <= 0.0 || s != 0.0 {
                return Err(format!(
                    "expected mean > 0 and se == 0.0 on zero-spread sim pack, got mean={m}, se={s}"
                ));
            }
            (m, s)
        }
        other => return Err(format!("expected Candidate result, got {:?}", other)),
    };

    bench
        .ledger_mut()
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l2", "state": "closed", "end_class": "OK", "commit": leg2_commit}),
        )
        .map_err(|e| format!("l2 end: {e}"))?;

    // Verify full ledger rebuild + verdict replay passes with 0 mismatches on `packs/sim`!
    let rebuild = bench
        .ledger_mut()
        .rebuild()
        .map_err(|e| format!("ledger rebuild: {e}"))?;
    if !rebuild.verdict_mismatches.is_empty() {
        return Err(format!(
            "verdict replay mismatch on packs/sim: {:?}",
            rebuild.verdict_mismatches
        ));
    }

    Ok(format!(
        "packs/sim passed all 9 conformance checks, account ceiling priced (+{ceiling_gain:.2} kops, se=0), claude->gpt cross-family takeover built deterministic accepted verdict (+{build_mean:.2} kops, se={build_se:.1}) with zero core changes"
    ))
}
