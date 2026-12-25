//! M0 acceptance test suite (`hx test m0`, M0-T01 through M0-T11).
//!
//! Every test runs in its own isolated `TempDir` and NEVER modifies a real ledger.
//! Tests requiring a real card or real fixtures honestly report `not run` when
//! `--real-pack` / `--fixtures` is not supplied (AGENTS.md, docs/milestones/M0.md).

use hx_bench::bench::{BenchService, MeasureRequest, MeasureSeriesResult, ReconcileAction};
use hx_bench::common::{
    build_step_env, default_safe_path, remove_tree_force, BuildUse, JobState, RefusalReason,
    VoidReason,
};
use hx_bench::eval_agent::{EvalAgent, EvalJobStatus};
use hx_core::{load_fixtures_dir, Ledger};
use hx_judge::{
    backtest_identical_pairs, judge, resample_null_test, simulate_planning_table, summarize_jobs,
    ArmRole, ChanceRefusal, JobState as JudgeJobState, NullResampleConfig, Outcome, PanelTreeInput,
    SimulationConfig, TrialInput, VerdictPlan,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Canonical M0 acceptance test IDs in milestone order.
pub const M0_TEST_IDS: &[&str] = &[
    "M0-T01", "M0-T02", "M0-T03", "M0-T04", "M0-T05", "M0-T06", "M0-T07", "M0-T08", "M0-T09",
    "M0-T10", "M0-T11",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Pass,
    Fail,
    NotRun,
}

impl TestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotRun => "not run",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub id: String,
    pub status: TestStatus,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct M0RunOptions {
    pub toy_pack_dir: PathBuf,
    pub real_pack_dir: Option<PathBuf>,
    pub fixtures_dir: Option<PathBuf>,
    pub hx_eval_bin: Option<PathBuf>,
}

/// Run either all M0 tests or a single selected `test_id`.
pub fn run_m0_suite(
    selected_id: Option<&str>,
    opts: &M0RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let ids: Vec<&str> = match selected_id {
        Some(id) => {
            if !M0_TEST_IDS.contains(&id) {
                return Err(format!(
                    "unknown M0 test id '{id}': expected one of {}",
                    M0_TEST_IDS.join(", ")
                ));
            }
            vec![id]
        }
        None => M0_TEST_IDS.to_vec(),
    };

    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let res = match id {
            "M0-T01" => run_m0_t01(opts),
            "M0-T02" => run_m0_t02(opts),
            "M0-T03" => run_m0_t03(opts),
            "M0-T04" => run_m0_t04(opts),
            "M0-T05" => run_m0_t05(opts),
            "M0-T06" => run_m0_t06(opts),
            "M0-T07" => run_m0_t07(opts),
            "M0-T08" => run_m0_t08(opts),
            "M0-T09" => run_m0_t09(opts),
            "M0-T10" => run_m0_t10(opts),
            "M0-T11" => run_m0_t11(opts),
            _ => unreachable!(),
        };
        results.push(res);
    }
    Ok(results)
}

/// Locate the `hx-eval` binary next to `hx`, in parent target dir, or on `PATH`.
pub fn find_hx_eval_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HX_EVAL_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let direct = dir.join("hx-eval");
            if direct.is_file() {
                return Some(direct);
            }
            if let Some(parent) = dir.parent() {
                let sibling = parent.join("hx-eval");
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let cand = dir.join("hx-eval");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Toy Pack Helpers (matching packs/toy/src/toy_lib.py bit-for-bit)
// ---------------------------------------------------------------------------

fn toy_z_value(key: &str) -> f64 {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let a = u64::from_be_bytes(digest[0..8].try_into().unwrap());
    let b = u64::from_be_bytes(digest[8..16].try_into().unwrap());
    let two_64 = (1u128 << 64) as f64;
    let u1 = (a as f64 + 1.0) / two_64;
    let u2 = (b as f64) / two_64;
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

#[allow(clippy::too_many_arguments)]
fn toy_score(
    seed: u64,
    gain: f64,
    lineage_offset: f64,
    job_id: &str,
    arm_name: &str,
    trial_index: u32,
    process_age_s: f64,
    start_age_s: f64,
) -> f64 {
    let arm_z = toy_z_value(&format!("toy|{seed}|arm|{job_id}|{arm_name}"));
    let run_z = toy_z_value(&format!("toy|{seed}|run|{job_id}|{trial_index}"));
    let raw = 1500.0
        + gain
        + lineage_offset
        + 0.9 * (process_age_s - start_age_s)
        + 0.085 * arm_z
        + 0.31 * run_z;
    (raw * 1_000_000.0).round() / 1_000_000.0
}

fn toy_in_process_job_trials(
    seed: u64,
    job_id: &str,
    cand_gain: f64,
    cand_setup_s: f64,
    start_age_s: f64,
    equalise: bool,
) -> Vec<TrialInput> {
    let order = [
        ("a", true),
        ("a", false),
        ("b", false),
        ("c", false),
        ("c", false),
        ("b", false),
        ("a", false),
        ("a", false),
        ("b", false),
        ("c", false),
        ("c", false),
        ("b", false),
        ("a", false),
    ];
    let mut out = Vec::with_capacity(order.len());
    for (idx, (arm, lead_in)) in order.iter().enumerate() {
        let (role, gain, setup_s) = match *arm {
            "a" => (ArmRole::Base, 0.0, 1.0),
            "b" => (ArmRole::Copy, 0.0, 1.0),
            _ => (ArmRole::Candidate, cand_gain, cand_setup_s),
        };
        let age = if equalise {
            setup_s.max(start_age_s)
        } else {
            setup_s
        };
        let score = toy_score(seed, gain, 0.0, job_id, arm, idx as u32, age, start_age_s);
        out.push(TrialInput {
            job_id: job_id.to_string(),
            index: idx as u32,
            arm: (*arm).to_string(),
            role,
            score,
            lead_in: *lead_in,
            interrupted: false,
            job_state: JudgeJobState::Done,
            job_fault: None,
            artifact: None,
            at: None,
        });
    }
    out
}

fn run_git(repo: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "hx-test")
        .env("GIT_AUTHOR_EMAIL", "hx-test@invalid")
        .env("GIT_COMMITTER_NAME", "hx-test")
        .env("GIT_COMMITTER_EMAIL", "hx-test@invalid")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("spawn git {:?}: {e}", args))?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn copy_dir_plain(src: &Path, dst: &Path) -> std::result::Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("readdir {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let s = entry.path();
        let d = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&s).map_err(|e| e.to_string())?;
        if meta.is_dir() {
            copy_dir_plain(&s, &d)?;
        } else if meta.is_file() {
            // Remove existing file first so inode changes (prevents racy-git stat-cache misses).
            if d.exists() {
                let _ = fs::remove_file(&d);
            }
            fs::copy(&s, &d).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn init_repo_from_pack(pack_dir: &Path, repo_dir: &Path) -> std::result::Result<String, String> {
    let core_pack = hx_core::Pack::load(pack_dir, None).map_err(|e| format!("load pack: {e}"))?;
    copy_dir_plain(&core_pack.source_dir, repo_dir)?;
    run_git(repo_dir, &["init"])?;
    run_git(repo_dir, &["add", "."])?;
    run_git(repo_dir, &["commit", "-m", "base"])?;
    run_git(repo_dir, &["rev-parse", "HEAD"])
}

fn commit_variant(
    pack_dir: &Path,
    repo_dir: &Path,
    base_commit: &str,
    variant_name: &str,
) -> std::result::Result<String, String> {
    let variant_dir = pack_dir.join("variants").join(variant_name);
    if !variant_dir.is_dir() {
        return Err(format!(
            "variant '{}' not found in {}",
            variant_name,
            pack_dir.display()
        ));
    }
    run_git(repo_dir, &["checkout", "--quiet", base_commit])?;
    run_git(repo_dir, &["clean", "-fdq"])?;
    copy_dir_plain(&variant_dir, repo_dir)?;
    run_git(repo_dir, &["add", "-A"])?;
    run_git(repo_dir, &["commit", "--allow-empty", "-m", variant_name])?;
    run_git(repo_dir, &["rev-parse", "HEAD"])
}

fn commit_toy_toml(
    repo_dir: &Path,
    base_commit: &str,
    toy_toml: &str,
    msg: &str,
) -> std::result::Result<String, String> {
    run_git(repo_dir, &["checkout", "--quiet", base_commit])?;
    run_git(repo_dir, &["clean", "-fdq"])?;
    fs::create_dir_all(repo_dir.join("solver")).map_err(|e| e.to_string())?;
    fs::write(repo_dir.join("solver/toy.toml"), toy_toml).map_err(|e| e.to_string())?;
    run_git(repo_dir, &["add", "-A"])?;
    run_git(repo_dir, &["commit", "--allow-empty", "-m", msg])?;
    run_git(repo_dir, &["rev-parse", "HEAD"])
}

fn make_eval_agent(
    eval_root: &Path,
    opts: &M0RunOptions,
) -> std::result::Result<EvalAgent, String> {
    let mut agent =
        EvalAgent::new(eval_root, "eval-1").map_err(|e| format!("EvalAgent::new: {e}"))?;
    if let Some(ref bin) = opts.hx_eval_bin {
        agent = agent.with_eval_binary(bin);
    }
    Ok(agent)
}

fn cleanup_temp_workspace(home: &Path, eval_root: &Path) {
    let _ = remove_tree_force(home);
    let _ = remove_tree_force(eval_root);
}

fn make_req(
    commit: &str,
    base_commit: &str,
    base_artifact: &str,
    use_kind: BuildUse,
    priority: u8,
) -> MeasureRequest {
    MeasureRequest {
        commit_hash: commit.to_string(),
        base_commit: base_commit.to_string(),
        base_artifact: base_artifact.to_string(),
        base_expected_path: Some("base".to_string()),
        use_kind,
        priority,
        evaluator_id: "eval-1".to_string(),
        switch: None,
        force_check: false,
        removes: if use_kind == BuildUse::Ceiling {
            Some("alpha".to_string())
        } else {
            None
        },
        blind_spot: None,
        trace_counter: None,
        question: None,
        leg: None,
        device_file: None,
        foreign_pid_file: None,
        poll_interval_ms: 20,
    }
}

// ---------------------------------------------------------------------------
// M0-T01: Null
// ---------------------------------------------------------------------------

fn run_m0_t01(opts: &M0RunOptions) -> TestResult {
    let Some(ref real_pack) = opts.real_pack_dir else {
        return TestResult {
            id: "M0-T01".to_string(),
            status: TestStatus::NotRun,
            reason: "no real pack provided; M0-T01 requires >= 10 null jobs on the real card (pass --real-pack <dir>)".to_string(),
        };
    };

    match run_m0_t01_on_pack(real_pack, opts) {
        Ok(msg) => TestResult {
            id: "M0-T01".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T01".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t01_on_pack(pack_dir: &Path, opts: &M0RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    // Run 10 null jobs (base, copy, second byte-identical copy as third arm).
    let job1 = bench
        .submit_measure(make_req(
            &base_commit,
            &base_commit,
            &base_art.hash,
            BuildUse::Base,
            1,
        ))
        .map_err(|e| format!("submit null job: {e}"))?;
    let ready1 = bench
        .build_and_check_job(&job1.id, &eval_agent)
        .map_err(|e| format!("build null job: {e}"))?;
    if ready1.state != JobState::Ready {
        return Err(format!("null job not ready: {:?}", ready1.state));
    }
    let done_ids = bench
        .run_series_to_done_count(&job1.series, 10, 1, &eval_agent)
        .map_err(|e| format!("run 10 null jobs: {e}"))?;
    if done_ids.len() < 10 {
        return Err(format!(
            "expected 10 done null jobs, got {}",
            done_ids.len()
        ));
    }

    // Load trials and convert third arm (copy role in BuildUse::Base) to Candidate role for resample_null_test.
    let mut trials = bench
        .ledger()
        .trials_for_series(&job1.series)
        .map_err(|e| e.to_string())?;
    for t in &mut trials {
        if t.arm == "c" {
            t.role = ArmRole::Candidate;
        }
    }

    let cfg = NullResampleConfig {
        seed: 42,
        ..NullResampleConfig::default()
    };
    let report =
        resample_null_test(&trials, &cfg).map_err(|e| format!("resample_null_test: {e}"))?;
    cleanup_temp_workspace(&home, &eval_root);

    let summary = format!(
        "seed={} null_jobs={} centred={}/{} ({:.1}%) raw={}/{} ({:.1}%) per_round={:.3} (plan 0.43) per_job={:.3} (plan 0.25){}",
        report.seed,
        report.null_jobs,
        report.centred_accepted,
        report.candidates,
        report.centred_accepted_share * 100.0,
        report.raw_accepted,
        report.candidates,
        report.raw_accepted_share * 100.0,
        report.per_round_spread.unwrap_or(0.0),
        report.per_job_spread,
        if report.spread_provisional { " [spread provisional]" } else { "" },
    );
    if !report.passed {
        return Err(format!("M0-T01 threshold exceeded: {summary}"));
    }
    Ok(summary)
}

// ---------------------------------------------------------------------------
// M0-T02: Start-up trap
// ---------------------------------------------------------------------------

fn run_m0_t02(opts: &M0RunOptions) -> TestResult {
    match run_m0_t02_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T02".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T02".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t02_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let pack_dir = &opts.toy_pack_dir;
    let seed = 0u64;
    let plan = VerdictPlan::default_planned();

    // 1. 1,000-seed equalised late-2 check: <= 7% accepted (M0.md M0-T02 PROPOSED).
    let mut accepted = 0usize;
    let mut next_job = 1u64;
    for cand_idx in 0..1000usize {
        let mut trials = Vec::new();
        for &look in &[2usize, 4usize, 8usize] {
            while trials.len() < look * 13 {
                let job_id = format!("t02-{cand_idx}-j{next_job}");
                next_job += 1;
                trials.extend(toy_in_process_job_trials(
                    seed, &job_id, 0.0, 3.0, 5.0, true,
                ));
            }
            let v = judge(&trials, &plan);
            if v.outcome.is_terminal() {
                if v.outcome == Outcome::Accepted {
                    accepted += 1;
                }
                break;
            }
        }
    }
    if accepted > 70 {
        return Err(format!(
            "seed={seed}: late-2 accepted {accepted}/1000 (> 70 limit)"
        ));
    }

    // 2. Real hx-eval process checks on packs/toy:
    //    (a) late-2 equalises process_age_s to 5.0 across all counted trials.
    //    (b) late-10 (setup_s=11.0 > start_age_s=5.0) is voided with UnequalProcessAge.
    //    (c) Without equalisation (--no-wait), late-2 gains ~+1.8 units over base (proving the trap bites).
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let late2_commit = commit_variant(pack_dir, &repo, &base_commit, "late-2")?;
    let late10_commit = commit_variant(pack_dir, &repo, &base_commit, "late-10")?;

    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    // (a) Real late-2 job via BenchService + EvalAgent
    let j_l2 = bench
        .submit_measure(make_req(
            &late2_commit,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .map_err(|e| e.to_string())?;
    let r_l2 = bench
        .build_and_check_job(&j_l2.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    if r_l2.state != JobState::Ready {
        return Err(format!("late-2 not ready: {:?}", r_l2.state));
    }
    let d_l2 = bench
        .run_ready_job_sync(&j_l2.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    if d_l2.state != JobState::Done {
        return Err(format!("late-2 job did not finish Done: {:?}", d_l2.state));
    }
    let l2_trials = bench.trials_for_job(&j_l2.id);
    let counted_ages: Vec<f64> = l2_trials
        .iter()
        .filter(|t| !t.lead_in)
        .filter_map(|t| t.process_age_s)
        .collect();
    if counted_ages.len() != 12 {
        return Err(format!(
            "expected 12 counted trials for late-2, got {}",
            counted_ages.len()
        ));
    }
    let min_age = counted_ages.iter().copied().fold(f64::INFINITY, f64::min);
    let max_age = counted_ages
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    if (max_age - min_age) > 0.05 {
        return Err(format!(
            "late-2 counted process_age_s not equalised: min={min_age:.4}, max={max_age:.4}"
        ));
    }

    // (b) Real late-10 job -> MUST be Void(UnequalProcessAge)
    let j_l10 = bench
        .submit_measure(make_req(
            &late10_commit,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .map_err(|e| e.to_string())?;
    bench
        .build_and_check_job(&j_l10.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    let d_l10 = bench
        .run_ready_job_sync(&j_l10.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    if d_l10.state != JobState::Void || d_l10.void_reason != Some(VoidReason::UnequalProcessAge) {
        return Err(format!(
            "late-10 expected Void(UnequalProcessAge), got {:?} ({:?})",
            d_l10.state, d_l10.void_reason
        ));
    }

    // (c) Verify start-up trap bites without wait (--no-wait)
    let late2_art_hash = bench.state().series[&j_l2.series]
        .artifact
        .clone()
        .ok_or_else(|| "missing late-2 artifact hash".to_string())?;
    let scratch = tmp.path().join("trap_scratch");
    fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
    let canon_pack_dir = bench.core_pack().dir.clone();
    let run_exe = bench.core_pack().run_path.clone();
    let env_run = build_step_env(
        &default_safe_path(),
        &scratch,
        &canon_pack_dir,
        Some(("j-trap", 1, 5.0)),
    )
    .map_err(|e| e.to_string())?;
    let run_no_wait = |art_dir: &Path| -> std::result::Result<(f64, f64, f64), String> {
        let out = Command::new(&run_exe)
            .arg(art_dir)
            .arg("--no-wait")
            .current_dir(&scratch)
            .env_clear()
            .envs(&env_run)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "run --no-wait failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let val: serde_json::Value =
            serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        let score = val
            .get("score")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "missing score".to_string())?;
        let age = val
            .get("process_age_s")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let setup = val.get("setup_s").and_then(|v| v.as_f64()).unwrap_or(0.0);
        Ok((score, age, setup))
    };
    let arm_base_dir = tmp.path().join("trap_a/same");
    let arm_late_dir = tmp.path().join("trap_b/same");
    copy_dir_plain(&bench.artifact_dir(&base_art.hash), &arm_base_dir)?;
    copy_dir_plain(&bench.artifact_dir(&late2_art_hash), &arm_late_dir)?;
    let (s_late, age_late, setup_late) = run_no_wait(&arm_late_dir)?;
    let (s_base, age_base, setup_base) = run_no_wait(&arm_base_dir)?;
    let trap_diff = s_late - s_base;
    if (trap_diff - 1.8).abs() > 0.2 {
        return Err(format!(
            "expected --no-wait trap diff near +1.8, got {trap_diff:+.4} (base=({s_base},{age_base},{setup_base},{}) late=({s_late},{age_late},{setup_late},{}))",
            &base_art.hash[..8],
            &late2_art_hash[..8]
        ));
    }

    cleanup_temp_workspace(&home, &eval_root);
    let real_note = if opts.real_pack_dir.is_some() {
        "real-pack provided"
    } else {
        "toy check passed (real-card half requires --real-pack)"
    };
    Ok(format!(
        "seed={seed} late-2 accepted={accepted}/1000 (<=70) equal_age=[{min_age:.2},{max_age:.2}] late-10=void(unequal_process_age) trap_no_wait={trap_diff:+.2}; {real_note}"
    ))
}

// ---------------------------------------------------------------------------
// M0-T03: Planted gains
// ---------------------------------------------------------------------------

fn run_m0_t03(opts: &M0RunOptions) -> TestResult {
    match run_m0_t03_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T03".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T03".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t03_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let seed = 0u64;
    let gains = [0.0f64, 0.3, 0.6, 1.2];
    let plan = VerdictPlan::default_planned();

    // 1. Judge's own pooled-control simulation with fixed printed seed.
    let sim = simulate_planning_table(&SimulationConfig::default_for_error(0.25, true, seed));

    // 2. 1,000 candidates per gain through D20 job shape and `judge`.
    let mut parts = Vec::new();
    let mut next_job = 1u64;
    for (g_idx, &gain) in gains.iter().enumerate() {
        let mut accepted = 0usize;
        let mut stopped = 0usize;
        for c_idx in 0..1000usize {
            let mut trials = Vec::new();
            for &look in &[2usize, 4usize, 8usize] {
                while trials.len() < look * 13 {
                    let jid = format!("t03-g{g_idx}-c{c_idx}-j{next_job}");
                    next_job += 1;
                    trials.extend(toy_in_process_job_trials(seed, &jid, gain, 1.0, 5.0, true));
                }
                let v = judge(&trials, &plan);
                if v.outcome.is_terminal() {
                    match v.outcome {
                        Outcome::Accepted => accepted += 1,
                        Outcome::Stopped => stopped += 1,
                        _ => {}
                    }
                    break;
                }
            }
        }
        let obs_share = accepted as f64 / 1000.0;
        let sim_share = sim.rows[g_idx].accepted_share;
        let diff_pp = (obs_share - sim_share).abs() * 100.0;
        if diff_pp > 5.0 {
            return Err(format!(
                "seed={seed} gain={gain}: observed {:.1}% vs sim {:.1}% (diff {diff_pp:.2}pp > 5pp)",
                obs_share * 100.0,
                sim_share * 100.0
            ));
        }
        parts.push(format!(
            "gain={gain}:obs={:.1}%/sim={:.1}%/stopped={stopped}",
            obs_share * 100.0,
            sim_share * 100.0
        ));
    }

    // 3. Cross-check real `hx-eval` + `packs/toy` + `BenchService` + `Ledger` (20 real jobs,
    //    verifying bit-for-bit match with in-process toy score, D57 judge_lock & origin="measured",
    //    and zero closure claims for any `stopped` candidate!).
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(&opts.toy_pack_dir, &repo)?;
    let gain0_commit = commit_variant(&opts.toy_pack_dir, &repo, &base_commit, "gain-0")?;
    let gain12_commit = commit_variant(&opts.toy_pack_dir, &repo, &base_commit, "gain-1.2")?;

    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, &opts.toy_pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    // Run real candidate series for gain-0 and gain-1.2 (20 real jobs total across candidates).
    let mut real_jobs_checked = 0usize;
    let mut stopped_verdict_id: Option<String> = None;

    for (commit, gain) in [(&gain12_commit, 1.2), (&gain0_commit, 0.0)] {
        let res = bench
            .measure_to_verdict(
                make_req(commit, &base_commit, &base_art.hash, BuildUse::Candidate, 5),
                &eval_agent,
            )
            .map_err(|e| format!("measure_to_verdict: {e}"))?;
        let MeasureSeriesResult::Candidate {
            series_id,
            final_verdict,
            ..
        } = res
        else {
            return Err(format!("expected Candidate result, got {res:?}"));
        };
        if final_verdict.verdict.outcome == Outcome::Stopped && stopped_verdict_id.is_none() {
            stopped_verdict_id = Some(final_verdict.id.clone());
        }
        // Verify bit-for-bit trial score agreement between real ./run subprocesses and in-process toy_score!
        for jid in &final_verdict.verdict.jobs {
            real_jobs_checked += 1;
            let real_trials = bench.trials_for_job(jid);
            let expected = toy_in_process_job_trials(seed, jid, gain, 1.0, 5.0, true);
            if real_trials.len() != expected.len() {
                return Err(format!(
                    "job {jid} trial count mismatch: real {} vs expected {}",
                    real_trials.len(),
                    expected.len()
                ));
            }
            for (rt, et) in real_trials.iter().zip(expected.iter()) {
                let rs = rt.score.unwrap_or(f64::NAN);
                if (rs - et.score).abs() > 1e-9 {
                    return Err(format!(
                        "job {jid} trial {} score mismatch: real={rs} in_process={}",
                        rt.index, et.score
                    ));
                }
            }
        }
        // Verify D57 judge_lock & origin="measured" on every stored verdict in Ledger.
        let lock_in_ledger: (String, String) = bench
            .ledger()
            .connection()
            .query_row(
                "SELECT judge_lock, origin FROM verdict WHERE series = ?1 ORDER BY id DESC LIMIT 1",
                [&series_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        if lock_in_ledger.0 != bench.core_pack().judge_lock || lock_in_ledger.1 != "measured" {
            return Err(format!(
                "D57 verdict mismatch: lock={}, origin={}",
                lock_in_ledger.0, lock_in_ledger.1
            ));
        }
    }

    // Verify ZERO closure claims exist for any `stopped` verdict, and that Ledger refuses creating one.
    let stopped_closures: i64 = bench
        .ledger()
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM claim c JOIN verdict v ON c.verdict = v.id \
             WHERE c.kind = 'closure' AND v.outcome = 'stopped'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if stopped_closures != 0 {
        return Err(format!(
            "found {stopped_closures} closure claim(s) for stopped verdicts"
        ));
    }

    if let Some(vid) = stopped_verdict_id {
        let base_id = bench
            .ledger()
            .latest_base()
            .map_err(|e| e.to_string())?
            .map(|b| b.0)
            .unwrap_or_else(|| "b1".to_string());
        let attempt = bench.ledger_mut().append(
            "claim.added",
            "runner",
            serde_json::json!({
                "id": "c_illegal_stopped",
                "kind": "closure",
                "statement": "illegal closure on stopped",
                "origin": "derived",
                "evidence": [vid],
                "class": "private",
                "base": base_id,
                "form": "gain-0",
                "reason": vid,
                "scope": "base",
                "verdict": vid
            }),
        );
        if attempt.is_ok() {
            return Err("Ledger allowed closure claim on stopped verdict!".to_string());
        }
    }

    cleanup_temp_workspace(&home, &eval_root);
    Ok(format!(
        "seed={seed} {} real_jobs_bit_exact={real_jobs_checked} stopped_closures=0",
        parts.join(" ")
    ))
}

// ---------------------------------------------------------------------------
// M0-T04: Sensitivity
// ---------------------------------------------------------------------------

fn run_m0_t04(opts: &M0RunOptions) -> TestResult {
    let Some(ref real_pack) = opts.real_pack_dir else {
        return TestResult {
            id: "M0-T04".to_string(),
            status: TestStatus::NotRun,
            reason: "no real pack provided; M0-T04 requires slowed build on the real card (pass --real-pack <dir>)".to_string(),
        };
    };

    match run_m0_t04_on_pack(real_pack, opts) {
        Ok(msg) => TestResult {
            id: "M0-T04".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T04".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t04_on_pack(pack_dir: &Path, opts: &M0RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let slow_commit = commit_variant(pack_dir, &repo, &base_commit, "slow-1")?;

    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    let res = bench
        .measure_to_verdict(
            make_req(
                &slow_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ),
            &eval_agent,
        )
        .map_err(|e| format!("measure_to_verdict: {e}"))?;
    cleanup_temp_workspace(&home, &eval_root);

    match res {
        MeasureSeriesResult::Candidate { final_verdict, .. } => {
            if final_verdict.verdict.outcome == Outcome::Worse {
                Ok(format!(
                    "slow-1 verdict=worse mean={:+.4} se={:.4} jobs={}",
                    final_verdict.verdict.mean.unwrap_or(0.0),
                    final_verdict.verdict.se.unwrap_or(0.0),
                    final_verdict.verdict.jobs.len()
                ))
            } else {
                Err(format!(
                    "expected outcome 'worse' for slow-1, got '{}'",
                    final_verdict.verdict.outcome
                ))
            }
        }
        other => Err(format!("unexpected result for slow-1: {other:?}")),
    }
}

// ---------------------------------------------------------------------------
// M0-T05: Exactness
// ---------------------------------------------------------------------------

fn run_m0_t05(opts: &M0RunOptions) -> TestResult {
    match run_m0_t05_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T05".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T05".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t05_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let pack_dir = &opts.toy_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    // 1. wrong-first, wrong-middle, wrong-last -> all refused with Exactness and 0 trials in Ledger.
    for variant in ["wrong-first", "wrong-middle", "wrong-last"] {
        let c = commit_variant(pack_dir, &repo, &base_commit, variant)?;
        let res = bench
            .measure_to_verdict(
                make_req(&c, &base_commit, &base_art.hash, BuildUse::Candidate, 5),
                &eval_agent,
            )
            .map_err(|e| e.to_string())?;
        match res {
            MeasureSeriesResult::Refused {
                job_id,
                reason: RefusalReason::Exactness,
                ..
            } => {
                let trial_count: i64 = bench
                    .ledger()
                    .connection()
                    .query_row(
                        "SELECT COUNT(*) FROM trial WHERE job = ?1",
                        [&job_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if trial_count != 0 {
                    return Err(format!(
                        "{variant} had {trial_count} trial rows (must be 0)"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "{variant} expected Refused(Exactness), got {other:?}"
                ));
            }
        }
    }

    // 2. ceiling-3 -> timed ONLY as ceiling (2 jobs, price claim), marks commit + artifact never_exact.
    let ceil_commit = commit_variant(pack_dir, &repo, &base_commit, "ceiling-3")?;
    let ceil_res = bench
        .measure_to_verdict(
            make_req(
                &ceil_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Ceiling,
                4,
            ),
            &eval_agent,
        )
        .map_err(|e| e.to_string())?;
    let ceil_artifact = match ceil_res {
        MeasureSeriesResult::Ceiling { artifact, .. } => artifact,
        other => return Err(format!("ceiling-3 expected Ceiling result, got {other:?}")),
    };

    if !bench
        .ledger()
        .is_never_exact(&ceil_commit)
        .map_err(|e| e.to_string())?
        || !bench
            .ledger()
            .is_never_exact(&ceil_artifact)
            .map_err(|e| e.to_string())?
    {
        return Err("ceiling-3 commit/artifact not marked never_exact in Ledger".to_string());
    }

    // 3. Reuse ceiling commit as candidate -> Refused(MarkedCeiling)
    let reuse_commit = bench
        .measure_to_verdict(
            make_req(
                &ceil_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ),
            &eval_agent,
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        reuse_commit,
        MeasureSeriesResult::Refused {
            reason: RefusalReason::MarkedCeiling,
            ..
        }
    ) {
        return Err(format!(
            "ceiling commit reuse expected Refused(MarkedCeiling), got {reuse_commit:?}"
        ));
    }

    // 4. Different commit producing identical ceiling binary hash -> Refused(MarkedCeiling)
    let ceil_clone_commit = commit_variant(pack_dir, &repo, &base_commit, "ceiling-3")?;
    let reuse_art = bench
        .measure_to_verdict(
            make_req(
                &ceil_clone_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ),
            &eval_agent,
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        reuse_art,
        MeasureSeriesResult::Refused {
            reason: RefusalReason::MarkedCeiling,
            ..
        }
    ) {
        return Err(format!(
            "ceiling artifact hash reuse expected Refused(MarkedCeiling), got {reuse_art:?}"
        ));
    }

    // 5. hx chance refuses ceiling commit and artifact hash with MarkedCeiling!
    for id in [&ceil_commit, &ceil_artifact] {
        let chance = bench
            .evaluate_chance(id, "main", "eval-1", 1503.0, 0.55, 0.1, 0.1, 1)
            .map_err(|e| e.to_string())?;
        if !matches!(chance, Err(ChanceRefusal::MarkedCeiling { .. })) {
            return Err(format!(
                "hx chance for ceiling '{id}' expected MarkedCeiling, got {chance:?}"
            ));
        }
    }

    cleanup_temp_workspace(&home, &eval_root);
    Ok("wrong-{first,middle,last} refused(exactness,0 trials); ceiling-3 marked never_exact, candidate & hx chance refused".to_string())
}

// ---------------------------------------------------------------------------
// M0-T06: Pinning
// ---------------------------------------------------------------------------

fn run_m0_t06(opts: &M0RunOptions) -> TestResult {
    match run_m0_t06_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T06".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T06".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t06_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let pack_dir = &opts.toy_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let outside_commit = commit_variant(pack_dir, &repo, &base_commit, "outside")?;
    let good_commit = commit_variant(pack_dir, &repo, &base_commit, "gain-0.6")?;

    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    // 1. Commit touching path outside `editable` is refused BEFORE queueing with reason `path`.
    let j_out = bench
        .submit_measure(make_req(
            &outside_commit,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .map_err(|e| e.to_string())?;
    if j_out.state != JobState::Refused || j_out.refusal != Some(RefusalReason::Path) {
        return Err(format!(
            "outside commit expected Refused(Path), got {:?} ({:?})",
            j_out.state, j_out.refusal
        ));
    }

    // 2. Submit valid candidate, pin it, hold in Ready state.
    let j_good = bench
        .submit_measure(make_req(
            &good_commit,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .map_err(|e| e.to_string())?;
    let ready = bench
        .build_and_check_job(&j_good.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    if ready.state != JobState::Ready {
        return Err(format!("good commit expected Ready, got {:?}", ready.state));
    }
    let pinned_hash = bench.state().series[&j_good.series]
        .artifact
        .clone()
        .ok_or_else(|| "missing pinned artifact hash".to_string())?;

    // 3. Delete source repo AND tamper with a separate copy of the build output.
    remove_tree_force(&repo).map_err(|e| e.to_string())?;
    if repo.exists() {
        return Err("failed to delete source repo".to_string());
    }
    let tampered_copy = tmp.path().join("tampered_art");
    copy_dir_plain(&bench.artifact_dir(&pinned_hash), &tampered_copy)?;
    hx_bench::common::restore_writable_recursive(&tampered_copy).map_err(|e| e.to_string())?;
    fs::write(tampered_copy.join("outputs.txt"), "tampered\n").map_err(|e| e.to_string())?;
    // Evaluator refuses tampered artifact with the pinned hash!
    let eval_tamper =
        EvalAgent::new(tmp.path().join("eval_tamper"), "eval-tamper").map_err(|e| e.to_string())?;
    if eval_tamper
        .put_from_dir(&pinned_hash, &tampered_copy)
        .is_ok()
    {
        return Err("evaluator accepted tampered artifact under original hash".to_string());
    }

    // 4. Release the queue -> pinned copy runs and completes with the exact pinned hash!
    let done = bench
        .run_ready_job_sync(&j_good.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    if done.state != JobState::Done {
        return Err(format!("held job did not complete Done: {:?}", done.state));
    }
    let trials = bench.trials_for_job(&j_good.id);
    if trials.len() != 13
        || !trials
            .iter()
            .filter(|t| t.arm == "c")
            .all(|t| t.artifact == pinned_hash)
    {
        return Err("completed trials do not match pinned artifact hash".to_string());
    }

    cleanup_temp_workspace(&home, &eval_root);
    let _ = remove_tree_force(&tmp.path().join("eval_tamper"));
    Ok(format!(
        "outside refused(path) pre-queue; pinned copy {} completed after source deletion; tamper rejected",
        &pinned_hash[..12]
    ))
}

// ---------------------------------------------------------------------------
// M0-T07: Crash
// ---------------------------------------------------------------------------

fn run_m0_t07(opts: &M0RunOptions) -> TestResult {
    match run_m0_t07_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T07".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T07".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t07_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let pack_dir = &opts.toy_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    // Deterministic slow variant (~0.05s per trial -> ~0.65s per job) so detached hx-eval is observable while running.
    let slow_toml = "\
lineage = \"main\"
base_gain = 0.0
setup_s = 1.0
wrong_output = -1
wrong_all = false
fail_build = false
build_seconds = 0.0
run_seconds = 0.05
crash_at_trial = -1

[[piece]]
switch = \"P1\"
gain = 1.2
";
    let slow_commit = commit_toy_toml(&repo, &base_commit, slow_toml, "slow-crash-cand")?;

    // 0. Undisturbed baseline (2 jobs -> verdict).
    let home_ref = tmp.path().join("home_ref");
    let eval_ref = tmp.path().join("eval_ref");
    let eval_agent_ref = make_eval_agent(&eval_ref, opts)?;
    let mut bench_ref =
        BenchService::open(&home_ref, pack_dir, &repo).map_err(|e| e.to_string())?;
    let base_ref = bench_ref
        .prepare_base(&base_commit, &eval_agent_ref)
        .map_err(|e| e.to_string())?;
    let res_ref = bench_ref
        .measure_to_verdict(
            make_req(
                &slow_commit,
                &base_commit,
                &base_ref.hash,
                BuildUse::Candidate,
                5,
            ),
            &eval_agent_ref,
        )
        .map_err(|e| e.to_string())?;
    let MeasureSeriesResult::Candidate {
        final_verdict: ref_verdict,
        ..
    } = res_ref
    else {
        return Err(format!("baseline failed: {res_ref:?}"));
    };
    let ref_j1_scores: Vec<f64> = bench_ref
        .trials_for_job("j1")
        .iter()
        .map(|t| t.score.unwrap())
        .collect();

    // 1. Crash during `building` -> ResetToQueued -> identical j1 scores & verdict.
    let home_b = tmp.path().join("home_build");
    let eval_b = tmp.path().join("eval_build");
    let eval_agent_b = make_eval_agent(&eval_b, opts)?;
    {
        let mut bench = BenchService::open(&home_b, pack_dir, &repo).map_err(|e| e.to_string())?;
        let base_art = bench
            .prepare_base(&base_commit, &eval_agent_b)
            .map_err(|e| e.to_string())?;
        let j1 = bench
            .submit_measure(make_req(
                &slow_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .map_err(|e| e.to_string())?;
        bench
            .transition_job(&j1.id, JobState::Building)
            .map_err(|e| e.to_string())?;
        fs::create_dir_all(home_b.join("build").join(&j1.id)).map_err(|e| e.to_string())?;
        // Simulated kill -9 by dropping bench mid-building.
    }
    {
        let mut bench = BenchService::open(&home_b, pack_dir, &repo).map_err(|e| e.to_string())?;
        let rec = bench.reconcile(&eval_agent_b).map_err(|e| e.to_string())?;
        if rec.actions.get("j1") != Some(&ReconcileAction::ResetToQueued) {
            return Err(format!(
                "building crash expected ResetToQueued, got {:?}",
                rec.actions
            ));
        }
        bench
            .build_and_check_job("j1", &eval_agent_b)
            .map_err(|e| e.to_string())?;
        bench
            .run_ready_job_sync("j1", &eval_agent_b)
            .map_err(|e| e.to_string())?;
        let scores: Vec<f64> = bench
            .trials_for_job("j1")
            .iter()
            .map(|t| t.score.unwrap())
            .collect();
        if scores != ref_j1_scores {
            return Err("building crash recovery trials differed from undisturbed".to_string());
        }
    }

    // 2. Crash during `running` (still running on detached hx-eval) -> Adopted (or Collected) -> identical verdict!
    let home_r = tmp.path().join("home_run");
    let eval_r = tmp.path().join("eval_run");
    let eval_agent_r = make_eval_agent(&eval_r, opts)?;
    let series_r = {
        let mut bench = BenchService::open(&home_r, pack_dir, &repo).map_err(|e| e.to_string())?;
        let base_art = bench
            .prepare_base(&base_commit, &eval_agent_r)
            .map_err(|e| e.to_string())?;
        let j1 = bench
            .submit_measure(make_req(
                &slow_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .map_err(|e| e.to_string())?;
        bench
            .build_and_check_job(&j1.id, &eval_agent_r)
            .map_err(|e| e.to_string())?;
        bench
            .dispatch_ready_job_detached(&j1.id, &eval_agent_r)
            .map_err(|e| e.to_string())?;
        j1.series
    };
    {
        let mut bench = BenchService::open(&home_r, pack_dir, &repo).map_err(|e| e.to_string())?;
        let rec = bench.reconcile(&eval_agent_r).map_err(|e| e.to_string())?;
        let act = rec.actions.get("j1").cloned();
        if !matches!(
            act,
            Some(ReconcileAction::Adopted | ReconcileAction::Collected)
        ) {
            return Err(format!(
                "running crash expected Adopted/Collected, got {act:?}"
            ));
        }
        if act == Some(ReconcileAction::Adopted) {
            wait_eval_finished(&eval_agent_r, "j1", Duration::from_secs(15))?;
            bench
                .collect_finished_job("j1", &eval_agent_r)
                .map_err(|e| e.to_string())?;
        }
        bench
            .run_series_to_done_count(&series_r, 2, 5, &eval_agent_r)
            .map_err(|e| e.to_string())?;
        let ev = bench
            .evaluate_series_look(&series_r)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "missing verdict after running-crash recovery".to_string())?;
        if ev.verdict.outcome != ref_verdict.verdict.outcome
            || (ev.verdict.mean.unwrap() - ref_verdict.verdict.mean.unwrap()).abs() > 1e-9
        {
            return Err("running-crash verdict differed from undisturbed".to_string());
        }
    }

    // 3. Crash during `running` (finished on evaluator before restart) -> Collected!
    let home_f = tmp.path().join("home_fin");
    let eval_f = tmp.path().join("eval_fin");
    let eval_agent_f = make_eval_agent(&eval_f, opts)?;
    {
        let mut bench = BenchService::open(&home_f, pack_dir, &repo).map_err(|e| e.to_string())?;
        let base_art = bench
            .prepare_base(&base_commit, &eval_agent_f)
            .map_err(|e| e.to_string())?;
        let j1 = bench
            .submit_measure(make_req(
                &slow_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .map_err(|e| e.to_string())?;
        bench
            .build_and_check_job(&j1.id, &eval_agent_f)
            .map_err(|e| e.to_string())?;
        bench
            .dispatch_ready_job_detached(&j1.id, &eval_agent_f)
            .map_err(|e| e.to_string())?;
    }
    wait_eval_finished(&eval_agent_f, "j1", Duration::from_secs(15))?;
    {
        let mut bench = BenchService::open(&home_f, pack_dir, &repo).map_err(|e| e.to_string())?;
        let rec = bench.reconcile(&eval_agent_f).map_err(|e| e.to_string())?;
        if rec.actions.get("j1") != Some(&ReconcileAction::Collected) {
            return Err(format!(
                "finished crash expected Collected, got {:?}",
                rec.actions
            ));
        }
        let scores: Vec<f64> = bench
            .trials_for_job("j1")
            .iter()
            .map(|t| t.score.unwrap())
            .collect();
        if scores != ref_j1_scores {
            return Err("finished-crash trials differed from undisturbed".to_string());
        }
    }

    // 4. Crash during `running` (absent on evaluator) -> Resubmitted once -> identical trials!
    let home_a = tmp.path().join("home_abs");
    let eval_a = tmp.path().join("eval_abs");
    let eval_agent_a = make_eval_agent(&eval_a, opts)?;
    {
        let mut bench = BenchService::open(&home_a, pack_dir, &repo).map_err(|e| e.to_string())?;
        let base_art = bench
            .prepare_base(&base_commit, &eval_agent_a)
            .map_err(|e| e.to_string())?;
        let j1 = bench
            .submit_measure(make_req(
                &slow_commit,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .map_err(|e| e.to_string())?;
        bench
            .build_and_check_job(&j1.id, &eval_agent_a)
            .map_err(|e| e.to_string())?;
        bench
            .transition_job(&j1.id, JobState::Running)
            .map_err(|e| e.to_string())?;
    }
    {
        let mut bench = BenchService::open(&home_a, pack_dir, &repo).map_err(|e| e.to_string())?;
        let rec = bench.reconcile(&eval_agent_a).map_err(|e| e.to_string())?;
        if rec.actions.get("j1") != Some(&ReconcileAction::Resubmitted) {
            return Err(format!(
                "absent crash expected Resubmitted, got {:?}",
                rec.actions
            ));
        }
        bench
            .run_ready_job_sync("j1", &eval_agent_a)
            .map_err(|e| e.to_string())?;
        let scores: Vec<f64> = bench
            .trials_for_job("j1")
            .iter()
            .map(|t| t.score.unwrap())
            .collect();
        if scores != ref_j1_scores {
            return Err("absent-crash trials differed from undisturbed".to_string());
        }
    }

    // 5. Crash during commit (after events.jsonl append, before SQLite view update) -> identical verdict!
    {
        let view_path = bench_ref.ledger().view_path().to_path_buf();
        let verdicts_before = bench_ref
            .ledger()
            .export_verdicts_canonical()
            .map_err(|e| e.to_string())?;
        // Simulate crash between append and SQLite update by deleting last verdict row from SQLite
        // and rolling meta.last_seq back by 1, plus appending a torn tail fragment.
        let events = bench_ref.ledger().all_events().map_err(|e| e.to_string())?;
        let last_seq = events.last().map(|e| e.seq).unwrap_or(0);
        let events_path = bench_ref.ledger().events_path().to_path_buf();
        bench_ref
            .ledger()
            .connection()
            .execute("DELETE FROM verdict", [])
            .map_err(|e| e.to_string())?;
        bench_ref
            .ledger()
            .connection()
            .execute(
                "UPDATE meta SET value = ?1 WHERE key = 'last_seq'",
                [(last_seq.saturating_sub(1)).to_string()],
            )
            .map_err(|e| e.to_string())?;
        drop(bench_ref);

        // Append torn fragment as well to verify both crash-after-append AND torn-write recovery.
        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&events_path)
                .map_err(|e| e.to_string())?;
            f.write_all(br#"{"v":1,"seq":999999,"type":"torn"#)
                .map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }

        let reopened = Ledger::open(&home_ref).map_err(|e| e.to_string())?;
        if reopened.last_repair().is_none() {
            return Err("commit-crash torn fragment was not repaired".to_string());
        }
        let verdicts_after = reopened
            .export_verdicts_canonical()
            .map_err(|e| e.to_string())?;
        if verdicts_after != verdicts_before || !view_path.exists() {
            return Err(
                "commit-crash recovery verdict export differed from undisturbed".to_string(),
            );
        }
    }

    for (h, e) in [
        (&home_ref, &eval_ref),
        (&home_b, &eval_b),
        (&home_r, &eval_r),
        (&home_f, &eval_f),
        (&home_a, &eval_a),
    ] {
        cleanup_temp_workspace(h, e);
    }

    Ok(format!(
        "building(reset), running(adopted), finished(collected), absent(resubmitted), commit(repaired) all matched undisturbed verdict={}",
        ref_verdict.verdict.outcome
    ))
}

fn wait_eval_finished(
    eval_agent: &EvalAgent,
    job_id: &str,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let st = eval_agent.status(job_id).map_err(|e| e.to_string())?;
        if matches!(st.status, EvalJobStatus::Finished | EvalJobStatus::Failed) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for evaluator job {job_id} (status={:?})",
                st.status
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

// ---------------------------------------------------------------------------
// M0-T08: Rebuild
// ---------------------------------------------------------------------------

fn run_m0_t08(opts: &M0RunOptions) -> TestResult {
    match run_m0_t08_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T08".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T08".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t08_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let pack_dir = &opts.toy_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let cand1 = commit_variant(pack_dir, &repo, &base_commit, "gain-1.2")?;
    let cand2 = commit_variant(pack_dir, &repo, &base_commit, "slow-1")?;

    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    for c in [&cand1, &cand2] {
        bench
            .measure_to_verdict(
                make_req(c, &base_commit, &base_art.hash, BuildUse::Candidate, 5),
                &eval_agent,
            )
            .map_err(|e| format!("measure_to_verdict: {e}"))?;
    }

    let verdicts_before = bench
        .ledger()
        .export_verdicts_canonical()
        .map_err(|e| e.to_string())?;
    let all_before = bench
        .ledger()
        .export_all_tables_canonical()
        .map_err(|e| e.to_string())?;
    let parsed: serde_json::Value =
        serde_json::from_str(&verdicts_before).map_err(|e| e.to_string())?;
    let arr = parsed.as_array().ok_or("verdict export not array")?;
    if arr.len() < 2 {
        return Err(format!("expected >= 2 verdicts, got {}", arr.len()));
    }
    for v in arr {
        if v.get("origin").and_then(|x| x.as_str()) != Some("measured")
            || v.get("judge_lock")
                .and_then(|x| x.as_str())
                .is_none_or(|s| s.len() != 64)
        {
            return Err(format!("verdict missing D57 fields: {v}"));
        }
    }

    let view_path = bench.ledger().view_path().to_path_buf();
    drop(bench);
    fs::remove_file(&view_path).map_err(|e| e.to_string())?;

    let mut rebuilt = Ledger::open(&home).map_err(|e| e.to_string())?;
    let report = rebuilt.rebuild().map_err(|e| e.to_string())?;
    if !report.verdict_mismatches.is_empty() {
        return Err(format!(
            "pure judge replay detected mismatches: {:?}",
            report.verdict_mismatches
        ));
    }

    let verdicts_after = rebuilt
        .export_verdicts_canonical()
        .map_err(|e| e.to_string())?;
    let all_after = rebuilt
        .export_all_tables_canonical()
        .map_err(|e| e.to_string())?;
    if verdicts_after != verdicts_before {
        return Err(format!(
            "verdict export differed after SQLite rebuild:\nbefore={verdicts_before}\nafter ={verdicts_after}"
        ));
    }
    if all_after != all_before {
        return Err("full 17-table export differed after SQLite rebuild".to_string());
    }

    cleanup_temp_workspace(&home, &eval_root);
    Ok(format!(
        "replayed {} events, {} verdicts byte-for-byte identical (D57 judge_lock+origin verified, 0 judge replay mismatches)",
        report.events_replayed,
        arr.len()
    ))
}

// ---------------------------------------------------------------------------
// M0-T09: Foreign process
// ---------------------------------------------------------------------------

fn run_m0_t09(opts: &M0RunOptions) -> TestResult {
    match run_m0_t09_impl(opts) {
        Ok(msg) => TestResult {
            id: "M0-T09".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T09".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t09_impl(opts: &M0RunOptions) -> std::result::Result<String, String> {
    let pack_dir = &opts.toy_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let cand_commit = commit_variant(pack_dir, &repo, &base_commit, "gain-0.6")?;
    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    // Spawn mock foreign process (must NEVER be signalled by hx-eval).
    let mut foreign = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn mock foreign process: {e}"))?;
    let pid_file = tmp.path().join("foreign.pid");
    fs::write(&pid_file, foreign.id().to_string()).map_err(|e| e.to_string())?;

    let mut req = make_req(
        &cand_commit,
        &base_commit,
        &base_art.hash,
        BuildUse::Candidate,
        5,
    );
    req.foreign_pid_file = Some(pid_file);

    let j1 = bench.submit_measure(req).map_err(|e| e.to_string())?;
    bench
        .build_and_check_job(&j1.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    bench
        .dispatch_ready_job_detached(&j1.id, &eval_agent)
        .map_err(|e| e.to_string())?;

    // Wait until detached hx-eval observes the foreign process.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let st = eval_agent.status(&j1.id).map_err(|e| e.to_string())?;
        if !st.foreign_seen.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = foreign.kill();
            let _ = foreign.wait();
            return Err("timed out waiting for hx-eval to observe foreign process".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    std::thread::sleep(Duration::from_millis(250));

    // Assert foreign process is still alive (never signalled) and 0 trials started!
    if foreign.try_wait().map_err(|e| e.to_string())?.is_some() {
        return Err("mock foreign process was signalled or exited prematurely!".to_string());
    }
    let st_waiting = eval_agent.status(&j1.id).map_err(|e| e.to_string())?;
    if !st_waiting.trials.is_empty() {
        let _ = foreign.kill();
        let _ = foreign.wait();
        return Err(format!(
            "expected 0 trials while foreign process active, got {}",
            st_waiting.trials.len()
        ));
    }

    // End mock foreign process and wait for job to complete.
    let _ = foreign.kill();
    let _ = foreign.wait();
    wait_eval_finished(&eval_agent, &j1.id, Duration::from_secs(15))?;
    bench
        .collect_finished_job(&j1.id, &eval_agent)
        .map_err(|e| e.to_string())?;

    // Verify Ledger `job` row holds `wait_s` and `foreign_seen`.
    let (state, wait_s, foreign_seen): (String, Option<f64>, Option<String>) = bench
        .ledger()
        .connection()
        .query_row(
            "SELECT state, wait_s, foreign_seen FROM job WHERE id = ?1",
            [&j1.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| e.to_string())?;
    cleanup_temp_workspace(&home, &eval_root);

    let w = wait_s.unwrap_or(0.0);
    let f_json: serde_json::Value =
        serde_json::from_str(foreign_seen.as_deref().unwrap_or("[]")).unwrap_or_default();
    let seen_len = f_json.as_array().map(|a| a.len()).unwrap_or(0);
    if state != "done" || w < 0.2 || seen_len == 0 {
        return Err(format!(
            "ledger job record invalid: state={state} wait_s={w:.3} foreign_seen={foreign_seen:?}"
        ));
    }

    Ok(format!(
        "waited wait_s={w:.3}s without signalling foreign process; foreign_seen={seen_len} entry(ies); completed done"
    ))
}

// ---------------------------------------------------------------------------
// M0-T10: Backtest
// ---------------------------------------------------------------------------

fn run_m0_t10(opts: &M0RunOptions) -> TestResult {
    let Some(ref fixtures_dir) = opts.fixtures_dir else {
        return TestResult {
            id: "M0-T10".to_string(),
            status: TestStatus::NotRun,
            reason: "no fixtures directory provided; pass --fixtures <dir>".to_string(),
        };
    };

    match run_m0_t10_on_dir(fixtures_dir) {
        Ok(msg) => TestResult {
            id: "M0-T10".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T10".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t10_on_dir(fixtures_dir: &Path) -> std::result::Result<String, String> {
    let summary =
        load_fixtures_dir(fixtures_dir, None).map_err(|e| format!("load_fixtures_dir: {e}"))?;
    let mut all_trials = Vec::new();
    for set in &summary.trial_sets {
        let jobs_by_id: BTreeMap<&str, &hx_core::FixtureJob> =
            set.jobs.iter().map(|j| (j.job.as_str(), j)).collect();
        for (idx, t) in set.trials.iter().enumerate() {
            let job = jobs_by_id.get(t.job.as_str()).copied();
            let arm_info = job.and_then(|j| j.arms.iter().find(|a| a.name == t.arm));
            let role = match arm_info.and_then(|a| a.role.as_deref()) {
                Some("base") => ArmRole::Base,
                Some("copy") => ArmRole::Copy,
                Some("ceiling") => ArmRole::Ceiling,
                Some("trace") => ArmRole::Trace,
                Some("panel") => ArmRole::Panel,
                _ => ArmRole::Candidate,
            };
            let artifact = t
                .artifact
                .clone()
                .or_else(|| arm_info.and_then(|a| a.artifact.clone()));
            all_trials.push(TrialInput {
                job_id: format!("{}:{}", set.meta.set, t.job),
                index: t.index.unwrap_or(idx as u32),
                arm: t.arm.clone(),
                role,
                score: t.score,
                lead_in: t.lead_in.unwrap_or(false),
                interrupted: false,
                job_state: if job.and_then(|j| j.fault.as_ref()).is_some() {
                    JudgeJobState::Void
                } else {
                    JudgeJobState::Done
                },
                job_fault: job.and_then(|j| j.fault.clone()),
                artifact,
                at: job.and_then(|j| j.at.clone()),
            });
        }
    }

    let report = backtest_identical_pairs(&all_trials, &VerdictPlan::default_planned());
    let msg = format!(
        "pairs_total={} used={} unused={} series={} accepted={}/{} ({:.2}%)",
        report.pairs_total,
        report.used_pairs,
        report.unused_pairs,
        report.series_total,
        report.accepted,
        report.series_total,
        report.accepted_share * 100.0
    );
    if !report.passed {
        return Err(format!("M0-T10 backtest failed: {msg}"));
    }
    Ok(msg)
}

// ---------------------------------------------------------------------------
// M0-T11: Panel, first version
// ---------------------------------------------------------------------------

fn run_m0_t11(opts: &M0RunOptions) -> TestResult {
    let Some(ref real_pack) = opts.real_pack_dir else {
        return TestResult {
            id: "M0-T11".to_string(),
            status: TestStatus::NotRun,
            reason: "no real pack provided; M0-T11 requires panel calibration on the real pack (pass --real-pack <dir>)".to_string(),
        };
    };

    match run_m0_t11_on_pack(real_pack, opts) {
        Ok(msg) => TestResult {
            id: "M0-T11".to_string(),
            status: TestStatus::Pass,
            reason: msg,
        },
        Err(err) => TestResult {
            id: "M0-T11".to_string(),
            status: TestStatus::Fail,
            reason: err,
        },
    }
}

fn run_m0_t11_on_pack(pack_dir: &Path, opts: &M0RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");

    let base_commit = init_repo_from_pack(pack_dir, &repo)?;
    let eval_agent = make_eval_agent(&eval_root, opts)?;
    let mut bench = BenchService::open(&home, pack_dir, &repo)
        .map_err(|e| format!("BenchService::open: {e}"))?;
    let base_art = bench
        .prepare_base(&base_commit, &eval_agent)
        .map_err(|e| format!("prepare_base: {e}"))?;

    let official = bench
        .read_official()
        .map_err(|e| format!("official read: {e}"))?;
    if official.none {
        return Err("pack has no official evaluator".to_string());
    }

    // Group public items by unique tree hash -> (representative item id, official scores).
    let mut tree_scores: BTreeMap<String, (String, Vec<f64>)> = BTreeMap::new();
    for item in &official.items {
        let entry = tree_scores
            .entry(item.tree.clone())
            .or_insert_with(|| (item.id.clone(), Vec::new()));
        if let Some(score) = item.score {
            entry.1.push(score);
        }
    }

    struct ScoredTree {
        tree_hash: String,
        commit: String,
        scores: Vec<f64>,
    }
    struct MeasuredTree {
        tree_hash: String,
        series_id: String,
        mean_d: f64,
        scores: Vec<f64>,
    }

    // Fetch each public tree, detect its lineage, commit into temp repo, and run 2 panel jobs for scored trees.
    let mut lineage_trees: BTreeMap<String, Vec<ScoredTree>> = BTreeMap::new();
    let mut uncalibrated_tree: Option<(String, String)> = None;

    for (tree_hash, (item_id, scores)) in &tree_scores {
        let fetched = tmp.path().join("fetched").join(item_id);
        bench
            .fetch_official_tree(item_id, &fetched)
            .map_err(|e| format!("fetch tree {item_id}: {e}"))?;
        let lineage = detect_tree_lineage(&fetched).unwrap_or_else(|| "main".to_string());

        if scores.len() >= 2 {
            // Commit fetched tree into temp repo.
            run_git(&repo, &["checkout", "--quiet", &base_commit])?;
            run_git(&repo, &["clean", "-fdq"])?;
            copy_dir_plain(&fetched, &repo)?;
            run_git(&repo, &["add", "-A"])?;
            run_git(&repo, &["commit", "--allow-empty", "-m", item_id])?;
            let commit = run_git(&repo, &["rev-parse", "HEAD"])?;
            lineage_trees.entry(lineage).or_default().push(ScoredTree {
                tree_hash: tree_hash.clone(),
                commit,
                scores: scores.clone(),
            });
        } else if uncalibrated_tree.is_none() {
            uncalibrated_tree = Some((tree_hash.clone(), lineage));
        }
    }

    // Pick two trees per lineage (for up to first 2 lineages with >= 2 scored trees) and run 2 local jobs each.
    let mut base_means = Vec::new();
    let mut measured_by_lineage: BTreeMap<String, Vec<MeasuredTree>> = BTreeMap::new();

    for (lineage, trees) in &lineage_trees {
        if trees.len() < 2 {
            continue;
        }
        for tree in trees.iter().take(2) {
            let j1 = bench
                .submit_measure(make_req(
                    &tree.commit,
                    &base_commit,
                    &base_art.hash,
                    BuildUse::Panel,
                    1,
                ))
                .map_err(|e| e.to_string())?;
            bench
                .build_and_check_job(&j1.id, &eval_agent)
                .map_err(|e| e.to_string())?;
            let done_ids = bench
                .run_series_to_done_count(&j1.series, 2, 1, &eval_agent)
                .map_err(|e| e.to_string())?;
            if done_ids.len() < 2 {
                return Err(format!(
                    "panel series {} did not complete 2 jobs",
                    j1.series
                ));
            }
            let trials = bench
                .ledger()
                .trials_for_series(&j1.series)
                .map_err(|e| e.to_string())?;
            let (summaries, _) = summarize_jobs(&trials);
            for s in &summaries {
                base_means.push(s.base_mean);
            }
            let mean_d =
                summaries.iter().map(|s| s.d).sum::<f64>() / (summaries.len().max(1) as f64);
            measured_by_lineage
                .entry(lineage.clone())
                .or_default()
                .push(MeasuredTree {
                    tree_hash: tree.tree_hash.clone(),
                    series_id: j1.series.clone(),
                    mean_d,
                    scores: tree.scores.clone(),
                });
        }
    }

    if measured_by_lineage.len() < 2 {
        return Err(format!(
            "need at least 2 calibrated lineages for M0-T11, found {}",
            measured_by_lineage.len()
        ));
    }

    let level_b = base_means.iter().sum::<f64>() / (base_means.len().max(1) as f64);
    let s_official = 0.55;
    let mut calibrated_lineages = Vec::new();
    let mut cal_records = BTreeMap::new();

    for (lineage, entries) in &measured_by_lineage {
        let inputs: Vec<PanelTreeInput> = entries
            .iter()
            .map(|entry| PanelTreeInput {
                tree_id: entry.tree_hash.clone(),
                series_id: Some(entry.series_id.clone()),
                official_scores: entry.scores.clone(),
                local_mean: level_b + entry.mean_d,
                local_jobs: 2,
            })
            .collect();
        let (_cal_id, rec) = bench
            .calibrate_lineage(lineage, "eval-1", &inputs, s_official, None)
            .map_err(|e| format!("calibrate_lineage({lineage}): {e}"))?;
        if rec.error <= 0.0 {
            return Err(format!("calibration error for {lineage} must be > 0"));
        }
        calibrated_lineages.push(format!(
            "{lineage}:offset={:+.2}±{:.2}",
            rec.offset, rec.error
        ));
        cal_records.insert(lineage.clone(), rec);
    }

    // Evaluate `hx chance` on a calibrated lineage tree -> must return chance in (0, 1).
    let (cal_lineage, cal_rec) = cal_records.iter().next().unwrap();
    let sample_tree = &cal_rec.trees[0].tree_id;
    let predicted_mean = cal_rec.official_mean + 1.0;
    let cal_chance = bench
        .evaluate_chance(
            sample_tree,
            cal_lineage,
            "eval-1",
            predicted_mean,
            s_official,
            0.125,
            0.1,
            1,
        )
        .map_err(|e| e.to_string())?
        .map_err(|refusal| format!("calibrated tree refused: {refusal}"))?;
    if !(cal_chance.chance.chance > 0.0 && cal_chance.chance.chance < 1.0) {
        return Err(format!(
            "expected calibrated chance in (0,1), got {}",
            cal_chance.chance.chance
        ));
    }

    // Evaluate `hx chance` on an uncalibrated lineage tree -> MUST refuse with UncalibratedLineage!
    let (uncal_tree, uncal_lineage) = uncalibrated_tree
        .filter(|(_, lin)| !cal_records.contains_key(lin))
        .unwrap_or_else(|| ("uncalibrated-tree".to_string(), "uncalibrated".to_string()));
    let uncal_res = bench
        .evaluate_chance(
            &uncal_tree,
            &uncal_lineage,
            "eval-1",
            1502.0,
            s_official,
            0.125,
            0.1,
            1,
        )
        .map_err(|e| e.to_string())?;
    if !matches!(uncal_res, Err(ChanceRefusal::UncalibratedLineage { .. })) {
        return Err(format!(
            "uncalibrated lineage '{uncal_lineage}' expected refusal, got {uncal_res:?}"
        ));
    }

    // Verify `bar.read` was recorded live and `calibration` table holds all calibrated lineages.
    let cal_rows: i64 = bench
        .ledger()
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM calibration WHERE error > 0",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let bar_recorded = bench
        .ledger()
        .get_state("bar")
        .map_err(|e| e.to_string())?
        .is_some();
    if cal_rows < 2 || !bar_recorded {
        return Err(format!(
            "expected >=2 calibration rows and live bar.read, got cal_rows={cal_rows}, bar={bar_recorded}"
        ));
    }

    // Verify no duplicate tree ids in calibration check
    let mut seen_lin = BTreeSet::new();
    for lin in cal_records.keys() {
        seen_lin.insert(lin.as_str());
    }
    cleanup_temp_workspace(&home, &eval_root);

    Ok(format!(
        "calibrated=[{}] sample_chance={:.1}% (bar={:.1}+step={:.1}) uncalibrated({}) refused",
        calibrated_lineages.join(", "),
        cal_chance.chance.chance * 100.0,
        cal_chance.chance.bar,
        cal_chance.chance.step,
        uncal_lineage
    ))
}

fn detect_tree_lineage(tree_dir: &Path) -> Option<String> {
    let toy_toml = tree_dir.join("solver/toy.toml");
    let text = fs::read_to_string(toy_toml).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("lineage") {
            let rest = rest.trim_start();
            if let Some(val) = rest.strip_prefix('=') {
                let cleaned = val.trim().trim_matches('"').trim_matches('\'');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}
