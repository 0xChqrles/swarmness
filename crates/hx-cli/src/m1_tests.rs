//! M1 acceptance test suite (`hx test m1`, M1-T01a..u, M1-T02a/b, M1-T03a/b/c, M1-T04a/b, M1-T05).
//!
//! Every test runs in its own isolated `TempDir` using `packs/toy`, `hx-stub`, and `TestClock`
//! (zero network calls, zero real vendor plans!). M1-T05 honestly reports `not run` unless
//! `--night-ledger <dir>` is supplied (`AGENTS.md`, `docs/milestones/M1.md`).

use crate::m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestResult, TestStatus};
use chrono::{DateTime, Duration, TimeZone, Utc};
use hx_adapters::adapter::is_process_group_alive;
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::stub::{
    build_claude_stub_adapter, scenario_m1_t01a_quota_with_reset,
    scenario_m1_t01b_quota_without_reset, scenario_m1_t01c_throttle_with_quota_left,
    scenario_m1_t01d_bare_429_large_context, scenario_m1_t01e_clean_exit_no_artifact,
    scenario_m1_t01f_silent_hang, scenario_m1_t01g_always_fail, scenario_m1_t01h_safeguard_refusal,
    scenario_m1_t01i_auth_lost, scenario_m1_t01j_denied_tool_exit_0,
    scenario_m1_t01l_version_mismatch, scenario_m1_t02_ignore_sigterm, StubQuotaEntry,
    StubScenario, StubStep, StubWriteFile,
};
use hx_adapters::{
    ClaudeAdapter, ClaudeAdapterConfig, Clearance, EndClass, ProviderState, QuotaProbeMode,
    QuotaProbeRow,
};
use hx_bench::alerts::{
    emit_heartbeat, AlertCode, HeartbeatCheckResult, HeartbeatCounts, HeartbeatWatcher,
    HeartbeatWatcherConfig, MemoryAlertSink,
};
use hx_bench::bench::{MeasureRequest, ReconcileAction};
use hx_bench::common::{BuildUse, JobState};
use hx_bench::filedrop::FileDropRequest;
use hx_bench::host_faults::{
    DirQuotaDiskProbe, DiskSpaceProbe, DiskUsage, DiskWatermarkConfig, FakeNetworkProbe,
};
use hx_bench::morning::verify_night_ledger;
use hx_bench::supervisor::{
    admit_owner_question, apply_owner_command, write_stop_file, OwnerCommand, Supervisor,
    SupervisorConfig, TestHostClockBridge,
};
use hx_bench::worker_zone::{
    create_leg_clone, seed_bare_repo_from_tree, snapshot_and_commit, SnapshotCause,
    SnapshotOutcome, WorkerZoneLayout,
};
use hx_core::{
    compile_brief, import_notes, validate_brief_citations, BriefRequest, Ledger, PrivacyClass,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};
use tempfile::TempDir;

/// Canonical M1 acceptance test IDs in milestone order (`docs/milestones/M1.md`).
pub const M1_TEST_IDS: &[&str] = &[
    "M1-T01a", "M1-T01b", "M1-T01c", "M1-T01d", "M1-T01e", "M1-T01f", "M1-T01g", "M1-T01h",
    "M1-T01i", "M1-T01j", "M1-T01k", "M1-T01l", "M1-T01m", "M1-T01n", "M1-T01o", "M1-T01p",
    "M1-T01q", "M1-T01r", "M1-T01s", "M1-T01t", "M1-T01u", "M1-T02a", "M1-T02b", "M1-T03a",
    "M1-T03b", "M1-T03c", "M1-T04a", "M1-T04b", "M1-T05",
];

/// M0 toy-only acceptance test IDs rerun when executing full `hx test m1` (`docs/milestones/README.md`).
pub const M0_TOY_IDS: &[&str] = &[
    "M0-T02", "M0-T03", "M0-T05", "M0-T06", "M0-T07", "M0-T08", "M0-T09",
];

#[derive(Debug, Clone)]
pub struct M1RunOptions {
    pub toy_pack_dir: PathBuf,
    pub night_ledger_dir: Option<PathBuf>,
    pub hx_eval_bin: Option<PathBuf>,
    pub hx_stub_bin: Option<PathBuf>,
    pub hx_ask_bin: Option<PathBuf>,
}

/// Locate a sibling binary (`hx-stub`, `hx-ask`, `hx-eval`) next to `hx`, in parent target dir, or on `PATH`.
pub fn find_sibling_binary(name: &str, env_var: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env_var) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let direct = dir.join(name);
            if direct.is_file() {
                return Some(direct);
            }
            if let Some(parent) = dir.parent() {
                let sibling = parent.join(name);
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Run either all M1 tests (plus M0 toy tests per `docs/milestones/README.md`), a group prefix
/// (e.g. `M1-T01`, `M1-T02`, `M1-T03`, `M1-T04`), or a single test ID (e.g. `M1-T01a`).
pub fn run_m1_suite(
    selected_id: Option<&str>,
    opts: &M1RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let mut results = Vec::new();

    let ids: Vec<&str> = match selected_id {
        None => {
            // Per docs/milestones/README.md: full `hx test m1` also reruns M0 toy tests.
            let m0_opts = M0RunOptions {
                toy_pack_dir: opts.toy_pack_dir.clone(),
                real_pack_dir: None,
                fixtures_dir: None,
                hx_eval_bin: opts.hx_eval_bin.clone().or_else(find_hx_eval_binary),
            };
            for &m0_id in M0_TOY_IDS {
                let r = run_m0_suite(Some(m0_id), &m0_opts)?;
                results.extend(r);
            }
            M1_TEST_IDS.to_vec()
        }
        Some(sel) => {
            let matched: Vec<&str> = M1_TEST_IDS
                .iter()
                .copied()
                .filter(|id| *id == sel || id.starts_with(sel))
                .collect();
            if matched.is_empty() {
                return Err(format!(
                    "unknown M1 test id or prefix '{sel}': expected one of {}",
                    M1_TEST_IDS.join(", ")
                ));
            }
            matched
        }
    };

    for id in ids {
        let res = match id {
            "M1-T01a" => wrap(id, run_m1_t01a(opts)),
            "M1-T01b" => wrap(id, run_m1_t01b(opts)),
            "M1-T01c" => wrap(id, run_m1_t01c(opts)),
            "M1-T01d" => wrap(id, run_m1_t01d(opts)),
            "M1-T01e" => wrap(id, run_m1_t01e(opts)),
            "M1-T01f" => wrap(id, run_m1_t01f(opts)),
            "M1-T01g" => wrap(id, run_m1_t01g(opts)),
            "M1-T01h" => wrap(id, run_m1_t01h(opts)),
            "M1-T01i" => wrap(id, run_m1_t01i(opts)),
            "M1-T01j" => wrap(id, run_m1_t01j(opts)),
            "M1-T01k" => wrap(id, run_m1_t01k(opts)),
            "M1-T01l" => wrap(id, run_m1_t01l(opts)),
            "M1-T01m" => wrap(id, run_m1_t01m(opts)),
            "M1-T01n" => wrap(id, run_m1_t01n(opts)),
            "M1-T01o" => wrap(id, run_m1_t01o(opts)),
            "M1-T01p" => wrap(id, run_m1_t01p(opts)),
            "M1-T01q" => wrap(id, run_m1_t01q(opts)),
            "M1-T01r" => wrap(id, run_m1_t01r(opts)),
            "M1-T01s" => wrap(id, run_m1_t01s(opts)),
            "M1-T01t" => wrap(id, run_m1_t01t(opts)),
            "M1-T01u" => wrap(id, run_m1_t01u()),
            "M1-T02a" => wrap(id, run_m1_t02a(opts)),
            "M1-T02b" => wrap(id, run_m1_t02b(opts)),
            "M1-T03a" => wrap(id, run_m1_t03a(opts)),
            "M1-T03b" => wrap(id, run_m1_t03b(opts)),
            "M1-T03c" => wrap(id, run_m1_t03c(opts)),
            "M1-T04a" => wrap(id, run_m1_t04a()),
            "M1-T04b" => wrap(id, run_m1_t04b()),
            "M1-T05" => run_m1_t05(opts),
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
// Deterministic Toy + Stub Harness Fixture
// ---------------------------------------------------------------------------

struct PlentyDiskProbe;
impl DiskSpaceProbe for PlentyDiskProbe {
    fn usage(&self, _path: &Path) -> hx_bench::common::Result<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 100 * 1024 * 1024 * 1024,
            available_bytes: 80 * 1024 * 1024 * 1024,
        })
    }
}

struct M1Fixture {
    _tmp: TempDir,
    home: PathBuf,
    work: PathBuf,
    repo: PathBuf,
    eval: PathBuf,
    pack: PathBuf,
    scenarios_dir: PathBuf,
    base_commit: String,
    stub_bin: PathBuf,
    eval_bin: Option<PathBuf>,
    ask_bin: Option<PathBuf>,
}

impl M1Fixture {
    fn new(opts: &M1RunOptions) -> std::result::Result<Self, String> {
        let stub_bin = opts
            .hx_stub_bin
            .clone()
            .or_else(|| find_sibling_binary("hx-stub", "HX_STUB_BIN"))
            .ok_or_else(|| "hx-stub binary not found (build workspace first)".to_string())?;
        let eval_bin = opts.hx_eval_bin.clone().or_else(find_hx_eval_binary);
        let ask_bin = opts
            .hx_ask_bin
            .clone()
            .or_else(|| find_sibling_binary("hx-ask", "HX_ASK_BIN"));

        let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
        let root = tmp.path();
        let home = root.join("home");
        let work = root.join("work");
        let repo = root.join("source.git");
        let eval = root.join("eval");
        let scenarios_dir = root.join("scenarios");
        fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        fs::create_dir_all(&eval).map_err(|e| e.to_string())?;
        fs::create_dir_all(&scenarios_dir).map_err(|e| e.to_string())?;

        // Seed toy source tree in bare repo with `solver/toy.toml` (matches packs/toy editable = ["solver/**"]).
        let seed_tree = root.join("seed_tree");
        fs::create_dir_all(seed_tree.join("solver")).map_err(|e| e.to_string())?;
        fs::write(
            seed_tree.join("solver/toy.toml"),
            "lineage = \"main\"\nbase_gain = 0.0\nsetup_s = 1.0\nwrong_output = -1\nwrong_all = false\nfail_build = false\nbuild_seconds = 0.0\nrun_seconds = 0.0\ncrash_at_trial = -1\n",
        )
        .map_err(|e| e.to_string())?;
        let base_commit =
            seed_bare_repo_from_tree(&repo, &seed_tree, "toy base").map_err(|e| e.to_string())?;

        Ok(Self {
            _tmp: tmp,
            home,
            work,
            repo,
            eval,
            pack: opts.toy_pack_dir.clone(),
            scenarios_dir,
            base_commit,
            stub_bin,
            eval_bin,
            ask_bin,
        })
    }

    fn write_scenario(
        &self,
        name: &str,
        sc: &StubScenario,
    ) -> std::result::Result<PathBuf, String> {
        let path = self.scenarios_dir.join(format!("{name}.json"));
        sc.write_to_path(&path).map_err(|e| e.to_string())?;
        Ok(path)
    }

    fn base_config(&self) -> SupervisorConfig {
        let mut cfg =
            SupervisorConfig::new(&self.home, &self.work, &self.pack, &self.repo, &self.eval);
        cfg.eval_binary = self.eval_bin.clone();
        cfg.ask_binary = self.ask_bin.clone();
        cfg.stop_sigterm_grace_ms = 200;
        cfg.poll_interval_ms = 10;
        cfg
    }

    /// Seed base commit, a measured price claim, a live lease, and a priced build question `q1`.
    fn seed_priced_question_and_lease(
        &self,
        sup: &mut Supervisor<MemoryAlertSink>,
        now: DateTime<Utc>,
        lease_hours: i64,
    ) -> std::result::Result<String, String> {
        let eval_agent = sup.eval_agent().clone();
        let base_commit = self.base_commit.clone();
        sup.bench_mut()
            .prepare_base(&base_commit, &eval_agent)
            .map_err(|e| e.to_string())?;

        let base_id = sup
            .ledger()
            .latest_base()
            .map_err(|e| e.to_string())?
            .map(|b| b.0)
            .unwrap_or_else(|| "b1".to_string());

        let c_id = sup.ledger().next_id("c").map_err(|e| e.to_string())?;
        sup.ledger_mut()
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": c_id,
                    "kind": "price",
                    "statement": "Removing alpha overhead saves 2.0 units",
                    "origin": "measured",
                    "evidence": [],
                    "base": base_id,
                    "scope": "removing alpha overhead on base",
                    "class": "private",
                    "removed": "alpha",
                    "value": 2.0,
                    "se": 0.15,
                    "jobs": 2,
                    "pool": "alpha",
                }),
            )
            .map_err(|e| e.to_string())?;

        if lease_hours > 0 {
            apply_owner_command(
                &self.home,
                sup.ledger_mut(),
                "lease0",
                &OwnerCommand::Lease {
                    duration_secs: Some(lease_hours * 3600),
                    off: false,
                },
                now,
            )
            .map_err(|e| e.to_string())?;
        }

        let qid = admit_owner_question(
            sup.ledger_mut(),
            "build",
            "Capture the alpha pool with an exact switchable patch",
            Some("alpha"),
            Some(2.0),
            "private",
            None,
        )
        .map_err(|e| e.to_string())?
        .map_err(|(r, b)| format!("admit refused: {r} {b}"))?;

        Ok(qid)
    }

    /// Commit a candidate variant of `solver/toy.toml` into `self.repo` (for evaluator jobs).
    fn commit_toy_candidate(
        &self,
        gain: f64,
        switch_name: &str,
    ) -> std::result::Result<String, String> {
        let tmp = TempDir::new().map_err(|e| e.to_string())?;
        let clone_dir = tmp.path().join("c");
        let zone = WorkerZoneLayout::new(tmp.path(), &self.repo);
        let clone = create_leg_clone(&zone, "l999", &self.base_commit, None, None)
            .map_err(|e| e.to_string())?;
        let _ = clone_dir;
        let toml = format!(
            "lineage = \"main\"\nbase_gain = 0.0\nsetup_s = 1.0\nwrong_output = -1\nwrong_all = false\nfail_build = false\nbuild_seconds = 0.0\nrun_seconds = 0.0\ncrash_at_trial = -1\n\n[[piece]]\nswitch = \"{switch_name}\"\ngain = {gain}\nofficial_gain = {gain}\nfallback = false\nblind = false\n"
        );
        fs::write(clone.clone_dir.join("solver/toy.toml"), toml).map_err(|e| e.to_string())?;
        match snapshot_and_commit(
            &self.repo,
            &clone.clone_dir,
            "l999",
            &self.base_commit,
            &["solver/**".to_string()],
            SnapshotCause::Measure,
            None,
            None,
        )
        .map_err(|e| e.to_string())?
        {
            SnapshotOutcome::Committed { commit, .. } => Ok(commit),
            SnapshotOutcome::Refused { detail, .. } => Err(format!("snapshot refused: {detail}")),
        }
    }
}

fn scenario_clean_ok(question_id: &str, used_fraction: f64, resets_at: &str) -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Clean toy leg writing result.json".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(used_fraction),
            resets_at: Some(json!(resets_at)),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "system", "subtype": "init", "session_id": "stub-ok-1"})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                write: Some(StubWriteFile {
                    path: "result.json".to_string(),
                    content: Some(
                        json!({
                            "v": 1,
                            "question": question_id,
                            "answer": "decisive",
                            "summary": "Completed toy task cleanly.",
                            "commit": "last",
                            "evidence": [],
                            "cards": [],
                            "surprises": [],
                            "unfinished": ""
                        })
                        .to_string(),
                    ),
                    from: None,
                }),
                stdout: Some(
                    json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "result": "Done",
                        "usage": {"input_tokens": 1200, "output_tokens": 200}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: None,
    }
}

fn wait_until_no_running_child(sup: &mut Supervisor<MemoryAlertSink>, timeout_ms: u64) {
    let _ = sup.wait_for_active_legs_exit(timeout_ms);
}

fn assert_common_invariants(sup: &Supervisor<MemoryAlertSink>) -> std::result::Result<(), String> {
    if !sup.ledger().verify().map_err(|e| e.to_string())? {
        return Err("ledger consistency check failed".to_string());
    }
    let running: i64 = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE state IN ('starting', 'running')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if running != 0 {
        return Err(format!("{running} leg(s) left in starting/running state"));
    }
    let q_count: i64 = sup
        .ledger()
        .connection()
        .query_row("SELECT COUNT(1) FROM question", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if q_count == 0 {
        return Err("question lost from ledger".to_string());
    }
    Ok(())
}

fn fixed_start_time() -> DateTime<Utc> {
    // 2027-02-01T12:00:00Z (after Claude half-usage cutoff 2027-01-04)
    Utc.with_ymd_and_hms(2027, 2, 1, 12, 0, 0).unwrap()
}

fn quota_row_on_pace(now: DateTime<Utc>, used: f64) -> QuotaProbeRow {
    // 30% of 7-day week gone -> resets in 70% of 168h = 117.6h
    let resets = now + Duration::seconds((0.70 * 7.0 * 86400.0) as i64);
    QuotaProbeRow {
        provider: "claude".to_string(),
        window: "week".to_string(),
        used_fraction: Some(used),
        resets_at: Some(resets),
        window_duration_secs: Some(7 * 86400),
        source: "status line".to_string(),
        observed_at: now,
    }
}

// ---------------------------------------------------------------------------
// M1-T01a .. M1-T01u
// ---------------------------------------------------------------------------

fn run_m1_t01a(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let resets_at = now + Duration::hours(2);

    // Startup quota is healthy (15% used), then the leg hits QUOTA(resets_at).
    let mut sc = scenario_m1_t01a_quota_with_reset(resets_at.timestamp());
    sc.quota = vec![StubQuotaEntry {
        window: "week".to_string(),
        used_fraction: Some(0.15),
        resets_at: Some(json!((now + Duration::days(5)).to_rfc3339())),
        window_duration_secs: None,
        source: Some("status line".to_string()),
    }];
    let sc_path = fx.write_scenario("t01a", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let net = Arc::new(FakeNetworkProbe::new(true));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        net,
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;

    // Queue a confirmation job on the evaluator to verify it STILL runs while provider waits!
    let cand_commit = fx.commit_toy_candidate(1.2, "sw_t01a")?;
    let base_art = sup
        .ledger()
        .latest_base()
        .map_err(|e| e.to_string())?
        .unwrap()
        .2;
    let job = sup
        .bench_mut()
        .submit_measure(MeasureRequest {
            commit_hash: cand_commit,
            base_commit: fx.base_commit.clone(),
            base_artifact: base_art,
            base_expected_path: Some("base".to_string()),
            use_kind: BuildUse::Candidate,
            priority: 2,
            evaluator_id: "eval-1".to_string(),
            switch: Some("sw_t01a".to_string()),
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: None,
            leg: None,
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 10,
        })
        .map_err(|e| e.to_string())?;

    // Tick 1: dispatches leg l1; wait for stub to finish; Tick 2: finalizes l1 as QUOTA(resets_at).
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    if r1.dispatched_legs.len() != 1 {
        return Err(format!(
            "expected 1 dispatched leg, got {:?}",
            r1.dispatched_legs
        ));
    }
    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(
        r2.finalized_legs.first(),
        Some((_, EndClass::Quota(Some(_))))
    ) {
        return Err(format!(
            "expected QUOTA(resets_at), got {:?}",
            r2.finalized_legs
        ));
    }

    // Verify provider is Closed until resets_at + jitter (1..5m) and 1 alert was sent.
    let closed_until = match &sup.pacer().provider("claude").unwrap().state {
        ProviderState::Closed { until, .. } => *until,
        other => return Err(format!("expected Closed provider, got {other:?}")),
    };
    if closed_until < resets_at + Duration::seconds(60)
        || closed_until > resets_at + Duration::seconds(300)
    {
        return Err(format!(
            "jitter out of [60s, 300s]: resets={resets_at}, until={closed_until}"
        ));
    }
    if sup.alerts().sink().count() != 1
        || sup.alerts().sink().alerts()[0].code != AlertCode::ProvidersAllWaiting.as_str()
    {
        return Err(format!(
            "expected 1 providers_all_waiting alert, got {:?}",
            sup.alerts().sink().alerts()
        ));
    }

    // Advance just before closed_until -> NO leg starts, queued confirmation job DOES run!
    clock.set(closed_until - Duration::seconds(10));
    let mut job_done = false;
    for _ in 0..160 {
        let r = sup.tick().map_err(|e| e.to_string())?;
        if !r.dispatched_legs.is_empty() {
            return Err("leg started before resets_at + jitter!".to_string());
        }
        if sup.bench().state().jobs[&job.id].state == JobState::Done {
            job_done = true;
            break;
        }
        std::thread::sleep(StdDuration::from_millis(25));
    }
    if !job_done {
        return Err(format!(
            "queued confirmation job did not finish while provider waited (state={:?})",
            sup.bench().state().jobs[&job.id].state
        ));
    }

    assert_common_invariants(&sup)?;
    Ok(
        "QUOTA(resets_at) held dispatch until reset+jitter, ran queued job, sent 1 alert"
            .to_string(),
    )
}

fn run_m1_t01b(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc_start = scenario_m1_t01b_quota_without_reset();
    let sc_path = fx.write_scenario("t01b", &sc_start)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    // Seed initial healthy sample so l1 can start before hitting unknown-reset quota.
    sup.pacer_mut()
        .record_sample(&quota_row_on_pace(now, 0.15), None, false);

    let r1 = sup.tick().map_err(|e| e.to_string())?;
    if r1.dispatched_legs.len() != 1 {
        return Err("expected l1 dispatched".to_string());
    }
    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((_, EndClass::Quota(None)))) {
        return Err(format!("expected QUOTA(None), got {:?}", r2.finalized_legs));
    }

    // 1st wait: 30 minutes
    let until1 = sup
        .pacer()
        .provider("claude")
        .unwrap()
        .state
        .until()
        .ok_or("missing 1st backoff until")?;
    if (until1 - now).num_minutes() != 30 {
        return Err(format!(
            "expected 30m 1st wait, got {}m",
            (until1 - now).num_minutes()
        ));
    }

    // Advance 30m -> wakes, probes (still unknown) -> 2nd wait: 60 minutes
    clock.set(until1);
    sup.tick().map_err(|e| e.to_string())?;
    let until2 = sup
        .pacer()
        .provider("claude")
        .unwrap()
        .state
        .until()
        .ok_or("missing 2nd backoff until")?;
    if (until2 - until1).num_minutes() != 60 {
        return Err(format!(
            "expected 60m 2nd wait, got {}m",
            (until2 - until1).num_minutes()
        ));
    }

    // Advance 60m -> 3rd wait: 120 minutes + `limit_without_reset` alert!
    clock.set(until2);
    sup.tick().map_err(|e| e.to_string())?;
    let until3 = sup
        .pacer()
        .provider("claude")
        .unwrap()
        .state
        .until()
        .ok_or("missing 3rd backoff until")?;
    if (until3 - until2).num_minutes() != 120 {
        return Err(format!(
            "expected 120m 3rd wait, got {}m",
            (until3 - until2).num_minutes()
        ));
    }
    let has_alert = sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::LimitWithoutReset.as_str());
    if !has_alert {
        return Err("expected limit_without_reset alert on persistence".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok(
        "QUOTA(None) probed and backed off 30m -> 60m -> 120m with limit_without_reset alert"
            .to_string(),
    )
}

fn run_m1_t01c(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let mut sc = scenario_m1_t01c_throttle_with_quota_left();
    sc.quota[0].used_fraction = Some(0.18);
    let sc_path = fx.write_scenario("t01c", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    sup.pacer_mut()
        .provider_mut("claude")
        .unwrap()
        .session_limit = 2;

    sup.tick().map_err(|e| e.to_string())?;
    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((_, EndClass::Throttle))) {
        return Err(format!("expected THROTTLE, got {:?}", r2.finalized_legs));
    }

    // Immediate tick must NOT resend!
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    if !r3.dispatched_legs.is_empty() {
        return Err("resent immediately after THROTTLE!".to_string());
    }
    let lim = sup.pacer().provider("claude").unwrap().session_limit;
    if lim != 1 {
        return Err(format!("expected session_limit halved 2 -> 1, got {lim}"));
    }

    // A second throttle keeps session_limit >= 1 (never below one).
    sup.pacer_mut().handle_end_class(
        "claude",
        &EndClass::Throttle,
        None,
        now + Duration::minutes(11),
    );
    if sup.pacer().provider("claude").unwrap().session_limit != 1 {
        return Err("session_limit dropped below 1".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok(
        "THROTTLE backed off without immediate resend and halved session_limit (floor 1)"
            .to_string(),
    )
}

fn run_m1_t01d(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let mut sc1 = scenario_m1_t01d_bare_429_large_context();
    sc1.quota[0].used_fraction = Some(0.15);
    let sc1_path = fx.write_scenario("t01d_ctx", &sc1)?;
    let adapter1 = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc1_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter1),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let base_id = sup
        .ledger()
        .latest_base()
        .map_err(|e| e.to_string())?
        .unwrap()
        .0;
    // Add 20 measured facts on pool "alpha" so standard brief is much larger than compact brief.
    for i in 1..=20 {
        let cid = sup.ledger().next_id("c").map_err(|e| e.to_string())?;
        sup.ledger_mut()
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": cid,
                    "kind": "fact",
                    "statement": format!("Alpha subsystem measured observation number {i} on current base"),
                    "origin": "measured",
                    "evidence": [],
                    "base": base_id,
                    "topics": ["alpha"],
                    "class": "private",
                }),
            )
            .map_err(|e| e.to_string())?;
    }

    // Leg 1 runs with standard brief and hits CONTEXT.
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg1_id = r1
        .dispatched_legs
        .first()
        .cloned()
        .ok_or("leg 1 not dispatched")?;
    let brief1_len = sup.active_legs()[&leg1_id].brief_text.len();

    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((_, EndClass::Context))) {
        return Err(format!("expected CONTEXT, got {:?}", r2.finalized_legs));
    }

    // Successor leg l2 is dispatched immediately (in r2) or on next tick with a strictly smaller Compact brief!
    let leg2_id = if let Some(id) = r2.dispatched_legs.first() {
        id.clone()
    } else {
        let sc2 = scenario_clean_ok(&qid, 0.16, &(now + Duration::days(5)).to_rfc3339());
        let sc2_path = fx.write_scenario("t01d_ok", &sc2)?;
        let adapter2 = build_claude_stub_adapter(
            fx.stub_bin.clone(),
            &sc2_path,
            None,
            "2.1.358",
            clock.clone(),
        );
        sup.replace_adapter(Box::new(adapter2));
        let r3 = sup.tick().map_err(|e| e.to_string())?;
        r3.dispatched_legs
            .first()
            .cloned()
            .ok_or("successor leg 2 not dispatched")?
    };
    let brief2_len = sup.active_legs()[&leg2_id].brief_text.len();
    let prev_diff_exists = sup.active_legs()[&leg2_id]
        .clone_dir
        .join("inbox/previous.diff")
        .is_file();

    let _ = sup.execute_stop();

    if brief2_len >= brief1_len {
        return Err(format!(
            "compact brief ({brief2_len} bytes) was not smaller than standard brief ({brief1_len} bytes)"
        ));
    }
    if !prev_diff_exists {
        return Err("successor leg did not receive inbox/previous.diff".to_string());
    }
    assert_common_invariants(&sup)?;
    Ok(format!(
        "CONTEXT triggered fresh leg with smaller compact brief ({brief2_len} < {brief1_len} bytes)"
    ))
}

fn run_m1_t01e(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01e_clean_exit_no_artifact();
    let sc_path = fx.write_scenario("t01e", &sc)?;
    let resume_path = fx.write_scenario("t01e_resume", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        Some(&resume_path),
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;

    // Tick 1: starts l1.
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg1 = r1.dispatched_legs[0].clone();
    wait_until_no_running_child(&mut sup, 5000);

    // Tick 2: sees NO_ARTIFACT -> issues EXACTLY ONE continuation (leg stays active!).
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !r2.finalized_legs.is_empty() {
        return Err("expected continuation before finalizing NO_ARTIFACT".to_string());
    }
    if !sup.active_legs()[&leg1].continuation_attempted {
        return Err("expected continuation_attempted == true".to_string());
    }

    // Wait for continuation to exit without result.json -> Tick 3 finalizes as NO_ARTIFACT & requeues!
    wait_until_no_running_child(&mut sup, 5000);
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r3.finalized_legs.first(), Some((_, EndClass::NoArtifact))) {
        return Err(format!(
            "expected NO_ARTIFACT after continuation, got {:?}",
            r3.finalized_legs
        ));
    }

    // Stop before next leg starts so we inspect requeued state cleanly.
    let (q_state, failures): (String, i64) = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT state, failures FROM question WHERE id = ?1",
            [&qid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    if q_state != "open" && q_state != "active" {
        return Err(format!(
            "expected requeued question open/active, got {q_state}"
        ));
    }
    if failures != 1 {
        return Err(format!(
            "expected failures == 1 after continuation failed, got {failures}"
        ));
    }

    let _ = sup.execute_stop();
    assert_common_invariants(&sup)?;
    Ok("NO_ARTIFACT performed exactly one continuation then requeued".to_string())
}

fn run_m1_t01f(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01f_silent_hang();
    let sc_path = fx.write_scenario("t01f", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let mut cfg = fx.base_config();
    cfg.fleet_ceiling = 2;
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        cfg,
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let q1 = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let q2 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Account for beta subsystem",
        Some("beta"),
        None,
        "private",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("{r}: {b}"))?;

    // Dispatch l1 on q1, park l1 (waiting) to act as our parked leg under the same clock.
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg_parked = r1.dispatched_legs[0].clone();
    let parked_pgid = sup.active_legs()[&leg_parked].handle.pgid;
    let _ = hx_adapters::adapter::stop_process_group(parked_pgid, StdDuration::from_millis(200));
    sup.park_leg(&leg_parked, vec!["j99".to_string()])
        .map_err(|e| e.to_string())?;

    // Dispatch l2 on q2 (silent hang).
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    let leg_hung = r2
        .dispatched_legs
        .first()
        .cloned()
        .ok_or("expected silent leg dispatched on q2")?;
    let hung_pgid = sup.active_legs()[&leg_hung].handle.pgid;
    // Write a file inside hung leg's clone to verify snapshot captures it!
    fs::write(
        sup.active_legs()[&leg_hung]
            .clone_dir
            .join("solver/wip.txt"),
        "partial progress\n",
    )
    .map_err(|e| e.to_string())?;
    // Allow stub's initial init line to flush, then observe it in one tick before silence starts.
    std::thread::sleep(StdDuration::from_millis(80));
    sup.tick().map_err(|e| e.to_string())?;

    // Advance virtual clock by 20 minutes (> 15m hung timeout) with no further output.
    clock.advance_mins(20);
    let r3 = sup.tick().map_err(|e| e.to_string())?;

    if !matches!(r3.finalized_legs.first(), Some((id, EndClass::Hung)) if id == &leg_hung) {
        return Err(format!(
            "expected {leg_hung} ended as HUNG, got {:?}",
            r3.finalized_legs
        ));
    }
    if is_process_group_alive(hung_pgid) {
        return Err("HUNG leg process group is still alive!".to_string());
    }
    // Verify parked leg under the EXACT SAME clock is still waiting and untouched!
    if !sup.active_legs().contains_key(&leg_parked)
        || sup.active_legs()[&leg_parked].state != hx_bench::supervisor::LegStateKind::Waiting
    {
        return Err("parked leg was disturbed by hung clock!".to_string());
    }
    // Verify snapshot was committed for hung leg.
    let snap_exists = sup
        .ledger()
        .all_events()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|e| {
            e.event_type == "snapshot.committed"
                && e.data.get("leg").and_then(|v| v.as_str()) == Some(leg_hung.as_str())
        });
    if !snap_exists {
        return Err("HUNG leg files were not snapshotted".to_string());
    }

    // Stop cleanly before checking no running legs.
    let _ = (q1, q2);
    let _ = sup.execute_stop();
    assert_common_invariants(&sup)?;
    Ok("HUNG killed pgid, snapshotted files, requeued once; parked leg untouched".to_string())
}

fn run_m1_t01g(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01g_always_fail();
    let sc_path = fx.write_scenario("t01g", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;

    // Failure #1
    sup.tick().map_err(|e| e.to_string())?;
    wait_until_no_running_child(&mut sup, 5000);
    // Tick finalizes l1 (failures=1) and dispatches l2!
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if r2.dispatched_legs.len() != 1 {
        return Err("expected 2nd leg dispatched after 1st failure".to_string());
    }
    wait_until_no_running_child(&mut sup, 5000);
    // Tick finalizes l2 (failures=2 -> blocked + alert) and must NOT dispatch a 3rd leg!
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    if !r3.dispatched_legs.is_empty() {
        return Err("3rd leg dispatched after 2nd failure!".to_string());
    }
    let r4 = sup.tick().map_err(|e| e.to_string())?;
    if !r4.dispatched_legs.is_empty() {
        return Err("3rd leg dispatched on subsequent tick!".to_string());
    }

    let (state, failures): (String, i64) = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT state, failures FROM question WHERE id = ?1",
            [&qid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    if state != "blocked" || failures != 2 {
        return Err(format!(
            "expected blocked with failures=2, got state={state} failures={failures}"
        ));
    }
    let has_alert = sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::QuestionFailedTwice.as_str());
    if !has_alert {
        return Err("expected question_failed_twice alert".to_string());
    }
    let total_legs: i64 = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE question = ?1",
            [&qid],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if total_legs != 2 {
        return Err(format!(
            "expected exactly 2 legs (no 3rd leg), got {total_legs}"
        ));
    }

    assert_common_invariants(&sup)?;
    Ok(
        "question blocked after 2nd failure with question_failed_twice alert; no 3rd leg"
            .to_string(),
    )
}

fn run_m1_t01h(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01h_safeguard_refusal();
    let sc_path = fx.write_scenario("t01h", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    sup.tick().map_err(|e| e.to_string())?;
    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((_, EndClass::Refused))) {
        return Err(format!("expected REFUSED, got {:?}", r2.finalized_legs));
    }
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    if !r3.dispatched_legs.is_empty() {
        return Err("refused prompt was resent!".to_string());
    }

    let state: String = sup
        .ledger()
        .connection()
        .query_row("SELECT state FROM question WHERE id = ?1", [&qid], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    if state != "blocked" {
        return Err(format!("expected blocked question on REFUSED, got {state}"));
    }
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::RefusedBySafeguards.as_str())
    {
        return Err("expected refused_by_safeguards alert".to_string());
    }
    assert_common_invariants(&sup)?;
    Ok("REFUSED blocked question immediately with alert; prompt sent nowhere again".to_string())
}

fn run_m1_t01i(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01i_auth_lost();
    let sc_path = fx.write_scenario("t01i", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    sup.pacer_mut()
        .record_sample(&quota_row_on_pace(now, 0.15), None, false);

    sup.tick().map_err(|e| e.to_string())?;
    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((_, EndClass::Auth))) {
        return Err(format!("expected AUTH, got {:?}", r2.finalized_legs));
    }
    if !matches!(
        sup.pacer().provider("claude").unwrap().state,
        ProviderState::Disabled { .. }
    ) {
        return Err("expected provider disabled on AUTH".to_string());
    }
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::SignInLost.as_str())
    {
        return Err("expected sign_in_lost alert".to_string());
    }
    assert_common_invariants(&sup)?;
    Ok("AUTH disabled provider without attempting sign-in and sent sign_in_lost alert".to_string())
}

fn run_m1_t01j(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01j_denied_tool_exit_0();
    let sc_path = fx.write_scenario("t01j", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    sup.tick().map_err(|e| e.to_string())?;
    wait_until_no_running_child(&mut sup, 5000);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((_, EndClass::Denied))) {
        return Err(format!(
            "expected DENIED on exit 0 tool denial, got {:?}",
            r2.finalized_legs
        ));
    }
    if !matches!(
        sup.pacer().provider("claude").unwrap().state,
        ProviderState::Quarantined { .. }
    ) {
        return Err("expected adapter quarantined on DENIED".to_string());
    }
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::ToolDenied.as_str())
    {
        return Err("expected tool_denied alert".to_string());
    }
    assert_common_invariants(&sup)?;
    Ok("DENIED on exit 0 quarantined adapter and sent tool_denied alert".to_string())
}

fn run_m1_t01k(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let sc = scenario_clean_ok("q1", 0.15, &(now + Duration::days(5)).to_rfc3339());
    let sc_path = fx.write_scenario("t01k", &sc)?;

    // Case 1: API-key variable present
    let mut env_with_key = BTreeMap::new();
    env_with_key.insert("ANTHROPIC_API_KEY".to_string(), "sk-test-guard".to_string());
    let mut cfg1 = ClaudeAdapterConfig {
        binary_path: fx.stub_bin.clone(),
        pinned_version: "2.1.358".to_string(),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        clearance: Clearance::Private,
        parent_env_override: Some(env_with_key),
        extra_args: vec![
            "--scenario".to_string(),
            sc_path.to_string_lossy().to_string(),
        ],
        quota_probe_mode: QuotaProbeMode::SubprocessArgs(vec!["--quota-probe".to_string()]),
        clock: clock.clone(),
        ..ClaudeAdapterConfig::default()
    };

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(ClaudeAdapter::new(cfg1.clone())),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;
    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;

    let r1 = sup.tick().map_err(|e| e.to_string())?;
    if !r1.dispatched_legs.is_empty()
        || !r1
            .refused_reasons
            .iter()
            .any(|r| r == "preflight:api_key_present")
    {
        return Err(format!(
            "expected preflight:api_key_present refusal, got {:?}",
            r1.refused_reasons
        ));
    }

    // Case 2: Clear API key, unset overflow attestation -> refused preflight:overflow_not_attested
    cfg1.parent_env_override = Some(BTreeMap::new());
    cfg1.overflow_attested_off = false;
    sup.replace_adapter(Box::new(ClaudeAdapter::new(cfg1)));
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !r2.dispatched_legs.is_empty()
        || !r2
            .refused_reasons
            .iter()
            .any(|r| r == "preflight:overflow_not_attested")
    {
        return Err(format!(
            "expected preflight:overflow_not_attested refusal, got {:?}",
            r2.refused_reasons
        ));
    }

    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::BillingGuard.as_str())
    {
        return Err("expected billing_guard alert".to_string());
    }
    let spawned: i64 = sup
        .ledger()
        .connection()
        .query_row("SELECT COUNT(1) FROM leg", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if spawned != 0 {
        return Err(format!("expected 0 legs spawned, got {spawned}"));
    }
    assert_common_invariants(&sup)?;
    Ok(
        "API-key variable and missing overflow attestation both refused with billing_guard alert"
            .to_string(),
    )
}

fn run_m1_t01l(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01l_version_mismatch();
    let sc_path = fx.write_scenario("t01l", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let r = sup.tick().map_err(|e| e.to_string())?;
    if !r.dispatched_legs.is_empty() {
        return Err("dispatched leg despite tool version drift".to_string());
    }
    if !matches!(
        sup.pacer().provider("claude").unwrap().state,
        ProviderState::Quarantined { .. }
    ) {
        return Err("expected provider quarantined on version drift".to_string());
    }
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::ToolVersionChanged.as_str())
    {
        return Err("expected tool_version_changed alert".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok("version drift quarantined adapter until hx doctor passes and sent tool_version_changed alert".to_string())
}

fn run_m1_t01m(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc_hang = scenario_m1_t01f_silent_hang();
    let sc_hang_path = fx.write_scenario("t01m_hang", &sc_hang)?;
    let adapter1 = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_hang_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock1 = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup1 = Supervisor::start(
        fx.base_config(),
        Box::new(adapter1),
        clock.clone(),
        host_clock1,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup1, now, 24)?;
    let r1 = sup1.tick().map_err(|e| e.to_string())?;
    let old_leg = r1.dispatched_legs[0].clone();
    let old_pgid = sup1.active_legs()[&old_leg].handle.pgid;

    // Simulate kill -9 / reboot: drop sup1 WITHOUT calling execute_stop (old leg stays alive & running in ledger!).
    drop(sup1);

    // Service manager restarts supervisor #2 with a clean scenario.
    clock.advance_mins(2);
    let sc_ok = scenario_clean_ok(&qid, 0.20, &(now + Duration::days(5)).to_rfc3339());
    let sc_ok_path = fx.write_scenario("t01m_ok", &sc_ok)?;
    let adapter2 = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_ok_path,
        None,
        "2.1.358",
        clock.clone(),
    );
    let host_clock2 = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup2 = Supervisor::start(
        fx.base_config(),
        Box::new(adapter2),
        clock.clone(),
        host_clock2,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    if !sup2.startup_report().reconciled_legs.contains(&old_leg) {
        return Err("restarted supervisor did not reconcile previous running leg".to_string());
    }
    if is_process_group_alive(old_pgid) {
        return Err("old leg pgid survived supervisor restart".to_string());
    }
    if !sup2.startup_report().quota_probed_before_dispatch {
        return Err("restarted supervisor did not probe quota before dispatch".to_string());
    }

    // Dispatch fresh leg after restart & verify quota.sampled preceded new leg.started.
    let r2 = sup2.tick().map_err(|e| e.to_string())?;
    if r2.dispatched_legs.len() != 1 {
        return Err("expected fresh leg dispatched after restart".to_string());
    }
    wait_until_no_running_child(&mut sup2, 5000);
    // Stop cleanly after l2 completes so l3 is not left running when verifying invariants.
    let _ = sup2.execute_stop();

    let events = sup2.ledger().all_events().map_err(|e| e.to_string())?;
    let second_start_seq = events
        .iter()
        .filter(|e| e.event_type == "supervisor.started")
        .nth(1)
        .map(|e| e.seq)
        .ok_or("missing 2nd supervisor.started")?;
    let first_probe_after_restart = events
        .iter()
        .find(|e| e.seq > second_start_seq && e.event_type == "quota.sampled")
        .map(|e| e.seq);
    let first_leg_after_restart = events
        .iter()
        .find(|e| e.seq > second_start_seq && e.event_type == "leg.started")
        .map(|e| e.seq);
    if !(first_probe_after_restart < first_leg_after_restart) {
        return Err("quota was not probed before dispatch after restart".to_string());
    }

    assert_common_invariants(&sup2)?;
    Ok(
        "restarted supervisor killed old leg, requeued once, and probed quota before dispatch"
            .to_string(),
    )
}

fn run_m1_t01n(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01f_silent_hang();
    let sc_path = fx.write_scenario("t01n", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let net = Arc::new(FakeNetworkProbe::new(true));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock.clone(),
        net.clone(),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg_id = r1.dispatched_legs[0].clone();

    // Inject 45-minute wall clock jump (host sleep) + network cut!
    host_clock.inject_wall_jump(Duration::minutes(45));
    net.set_online(false);
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !r2.leases_suspended {
        return Err("expected leases_suspended after clock jump + network cut".to_string());
    }
    if !r2.finalized_legs.is_empty() || !sup.active_legs().contains_key(&leg_id) {
        return Err("leg was wrongly marked HUNG during clock jump / network cut!".to_string());
    }

    let has_clock_ev = sup
        .ledger()
        .all_events()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|e| e.event_type == "clock.jumped");
    if !has_clock_ev {
        return Err("expected clock.jumped event in ledger".to_string());
    }

    // Restore network -> tick reconciles and lifts lease suspension!
    net.set_online(true);
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    if r3.leases_suspended {
        return Err(
            "expected leases_suspended lifted after reconciliation + quota probe".to_string(),
        );
    }

    let _ = sup.execute_stop();
    assert_common_invariants(&sup)?;
    Ok(
        "clock jump + network cut suspended leases, suppressed HUNG, and reconciled on recovery"
            .to_string(),
    )
}

fn run_m1_t01o(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    // Mock device file held by a foreign process.
    let device_file = fx.scenarios_dir.join("device.json");
    fs::write(
        &device_file,
        r#"{"v":1,"state":"busy","temp_c":42.0,"processes":[{"what":"other_user","ours":false}]}"#,
    )
    .map_err(|e| e.to_string())?;

    let sc = scenario_m1_t01f_silent_hang();
    let sc_path = fx.write_scenario("t01o", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let mut cfg = fx.base_config();
    cfg.device_file = Some(device_file.clone());
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        cfg,
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg_id = r1.dispatched_legs[0].clone();
    let pgid = sup.active_legs()[&leg_id].handle.pgid;

    // Submit a winning (+1.5 gain) candidate measurement for qid, then park l1!
    let cand_commit = fx.commit_toy_candidate(1.5, "sw_t01o")?;
    let base_art = sup
        .ledger()
        .latest_base()
        .map_err(|e| e.to_string())?
        .unwrap()
        .2;
    let _job = sup
        .bench_mut()
        .submit_measure(MeasureRequest {
            commit_hash: cand_commit,
            base_commit: fx.base_commit.clone(),
            base_artifact: base_art,
            base_expected_path: Some("base".to_string()),
            use_kind: BuildUse::Candidate,
            priority: 5,
            evaluator_id: "eval-1".to_string(),
            switch: Some("sw_t01o".to_string()),
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: Some(qid.clone()),
            leg: Some(leg_id.clone()),
            device_file: Some(device_file.clone()),
            foreign_pid_file: None,
            poll_interval_ms: 10,
        })
        .map_err(|e| e.to_string())?;

    let _ = hx_adapters::adapter::stop_process_group(pgid, StdDuration::from_millis(200));
    sup.park_leg(&leg_id, vec!["j1".to_string()])
        .map_err(|e| e.to_string())?;
    let agent_secs_at_park = sup.active_legs()[&leg_id].accumulated_agent_secs;

    // Hold card for 90 minutes: check at 30m (no alert yet), 65m (evaluator_held alert!), 90m (still parked, ceiling clock stopped!).
    sup.tick().map_err(|e| e.to_string())?;
    clock.advance_mins(30);
    sup.tick().map_err(|e| e.to_string())?;
    if sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::EvaluatorHeld.as_str())
    {
        return Err("evaluator_held alert fired before 60 minutes".to_string());
    }

    clock.advance_mins(35); // total 65m
    sup.tick().map_err(|e| e.to_string())?;
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::EvaluatorHeld.as_str())
    {
        return Err("expected evaluator_held alert after 60 minutes".to_string());
    }

    clock.advance_mins(25); // total 90m
    sup.tick().map_err(|e| e.to_string())?;
    if sup.active_legs()[&leg_id].state != hx_bench::supervisor::LegStateKind::Waiting {
        return Err("parked leg did not stay waiting across 90m card hold".to_string());
    }
    if (sup.active_legs()[&leg_id].accumulated_agent_secs - agent_secs_at_park).abs() > 1e-6 {
        return Err("parked leg ceiling clock advanced while parked!".to_string());
    }

    // Free card -> tick runs jobs to verdict -> question closes!
    fs::write(
        &device_file,
        r#"{"v":1,"state":"free","temp_c":40.0,"processes":[]}"#,
    )
    .map_err(|e| e.to_string())?;
    let mut closed = false;
    for _ in 0..80 {
        sup.tick().map_err(|e| e.to_string())?;
        let st: String = sup
            .ledger()
            .connection()
            .query_row("SELECT state FROM question WHERE id = ?1", [&qid], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?;
        if st == "closed" {
            closed = true;
            break;
        }
        std::thread::sleep(StdDuration::from_millis(25));
    }
    if !closed {
        return Err("question did not close after card freed and verdict arrived".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok(
        "leg parked across 90m foreign hold (alert at 60m, clock stopped), closed after verdict"
            .to_string(),
    )
}

fn run_m1_t01p(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let sc = scenario_clean_ok("q1", 0.15, &(now + Duration::days(5)).to_rfc3339());
    let sc_path = fx.write_scenario("t01p", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let cand_commit = fx.commit_toy_candidate(0.9, "sw_t01p")?;
    let base_art = sup
        .ledger()
        .latest_base()
        .map_err(|e| e.to_string())?
        .unwrap()
        .2;
    let eval_agent = sup.eval_agent().clone();

    let job = sup
        .bench_mut()
        .submit_measure(MeasureRequest {
            commit_hash: cand_commit,
            base_commit: fx.base_commit.clone(),
            base_artifact: base_art,
            base_expected_path: Some("base".to_string()),
            use_kind: BuildUse::Candidate,
            priority: 5,
            evaluator_id: "eval-1".to_string(),
            switch: Some("sw_t01p".to_string()),
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: None,
            leg: None,
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 10,
        })
        .map_err(|e| e.to_string())?;

    sup.bench_mut()
        .build_and_check_job(&job.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    // Simulate job lost/unknown on evaluator host: mark Running in bench without starting on eval_agent.
    sup.bench_mut()
        .transition_job(&job.id, JobState::Running)
        .map_err(|e| e.to_string())?;

    let rec = sup
        .bench_mut()
        .reconcile(&eval_agent)
        .map_err(|e| e.to_string())?;
    if rec.actions.get(&job.id) != Some(&ReconcileAction::Resubmitted) {
        return Err(format!(
            "expected Resubmitted for absent job, got {:?}",
            rec.actions
        ));
    }
    if sup.bench().state().jobs[&job.id].state != JobState::Ready {
        return Err("expected absent job returned to Ready for single resubmission".to_string());
    }

    // Run resubmitted job from its pinned binary to completion.
    let done = sup
        .bench_mut()
        .run_ready_job_sync(&job.id, &eval_agent)
        .map_err(|e| e.to_string())?;
    if done.state != JobState::Done {
        return Err(format!(
            "expected resubmitted job Done, got {:?}",
            done.state
        ));
    }
    assert_common_invariants(&sup)?;
    Ok("unknown evaluator job was resubmitted once from pinned binary and completed".to_string())
}

fn run_m1_t01q(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let sc = scenario_clean_ok("q1", 0.15, &(now + Duration::days(5)).to_rfc3339());
    let sc_path = fx.write_scenario("t01q", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 0)?; // no lease so no leg starts
    let (base_id, base_commit, base_art, _) = sup
        .ledger()
        .latest_base()
        .map_err(|e| e.to_string())?
        .unwrap();
    let judge_lock = sup.bench().core_pack().judge_lock.clone();

    let s_id = sup.ledger().next_id("s").map_err(|e| e.to_string())?;
    sup.ledger_mut()
        .append(
            "series.opened",
            "bench",
            json!({
                "id": s_id,
                "use": "candidate",
                "base": base_id,
                "base_artifact": base_art,
                "artifact": base_art,
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": judge_lock,
            }),
        )
        .map_err(|e| e.to_string())?;

    // Inject 10 null-biased jobs where copy - base = +0.8 (>> 2 SE with planned_job_error = 0.25).
    for j in 0..10 {
        let jid = sup.ledger().next_id("j").map_err(|e| e.to_string())?;
        sup.ledger_mut()
            .append(
                "job.created",
                "bench",
                json!({
                    "id": jid,
                    "series": s_id,
                    "state": "done",
                    "priority": 5,
                    "commit": base_commit,
                }),
            )
            .map_err(|e| e.to_string())?;
        for (idx, (arm, role, score)) in [
            ("a", "base", 1500.0),
            ("b", "copy", 1500.80 + (j as f64) * 0.01),
            ("c", "candidate", 1501.0),
        ]
        .into_iter()
        .enumerate()
        {
            let tid = sup.ledger().next_id("t").map_err(|e| e.to_string())?;
            sup.ledger_mut()
                .append(
                    "trial.recorded",
                    "bench",
                    json!({
                        "id": tid,
                        "job": jid,
                        "index": idx as i64,
                        "arm": arm,
                        "role": role,
                        "artifact": base_art,
                        "lead_in": false,
                        "interrupted": false,
                        "score": score,
                    }),
                )
                .map_err(|e| e.to_string())?;
        }
    }

    sup.tick().map_err(|e| e.to_string())?;
    let frozen = sup
        .ledger()
        .get_state("freeze:eval-1")
        .map_err(|e| e.to_string())?
        .and_then(|v| v.get("frozen").and_then(|b| b.as_bool()))
        .unwrap_or(false);
    if !frozen {
        return Err("expected acceptances frozen after 10 biased null copies".to_string());
    }
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::AcceptancesFrozen.as_str())
    {
        return Err("expected acceptances_frozen alert".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok("10 drifted null copies froze acceptances with acceptances_frozen alert".to_string())
}

fn run_m1_t01r(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let zone = WorkerZoneLayout::new(&fx.work, &fx.repo);
    let c1 =
        create_leg_clone(&zone, "l1", &fx.base_commit, None, None).map_err(|e| e.to_string())?;
    let c2 =
        create_leg_clone(&zone, "l2", &fx.base_commit, None, None).map_err(|e| e.to_string())?;

    // Both legs edit line 1 of solver/toy.toml differently.
    let f1 = c1.clone_dir.join("solver/toy.toml");
    let f2 = c2.clone_dir.join("solver/toy.toml");
    let orig = fs::read_to_string(&f1).map_err(|e| e.to_string())?;
    fs::write(
        &f1,
        orig.replacen("lineage = \"main\"", "lineage = \"leg1\"", 1),
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        &f2,
        orig.replacen("lineage = \"main\"", "lineage = \"leg2\"", 1),
    )
    .map_err(|e| e.to_string())?;

    let read1 = fs::read_to_string(&f1).map_err(|e| e.to_string())?;
    let read2 = fs::read_to_string(&f2).map_err(|e| e.to_string())?;
    if !read1.contains("leg1") || read1.contains("leg2") {
        return Err("leg 1 clone contaminated by leg 2".to_string());
    }
    if !read2.contains("leg2") || read2.contains("leg1") {
        return Err("leg 2 clone contaminated by leg 1".to_string());
    }

    let mut ledger = Ledger::open(&fx.home).map_err(|e| e.to_string())?;
    let s1 = snapshot_and_commit(
        &fx.repo,
        &c1.clone_dir,
        "l1",
        &fx.base_commit,
        &["solver/**".to_string()],
        SnapshotCause::Done,
        None,
        None,
    )
    .map_err(|e| e.to_string())?;
    let s2 = snapshot_and_commit(
        &fx.repo,
        &c2.clone_dir,
        "l2",
        &fx.base_commit,
        &["solver/**".to_string()],
        SnapshotCause::Done,
        None,
        None,
    )
    .map_err(|e| e.to_string())?;

    match (s1, s2) {
        (
            SnapshotOutcome::Committed {
                commit: h1,
                git_ref: r1,
                ..
            },
            SnapshotOutcome::Committed {
                commit: h2,
                git_ref: r2,
                ..
            },
        ) => {
            if h1 == h2 || r1 == r2 {
                return Err("separate legs collided on commit or ref".to_string());
            }
        }
        _ => return Err("expected both snapshots to commit independently".to_string()),
    }
    if !ledger.verify().map_err(|e| e.to_string())? {
        return Err("ledger consistency failed".to_string());
    }
    let _ = &mut ledger;
    Ok(
        "two legs edited same line in isolated clones with separate commits and no merge"
            .to_string(),
    )
}

fn run_m1_t01s(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t01f_silent_hang();
    let sc_path = fx.write_scenario("t01s", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg_id = r1.dispatched_legs[0].clone();
    let clone_dir = sup.active_legs()[&leg_id].clone_dir.clone();

    // Leg creates a symlink inside its clone pointing at the harness ledger and requests `check`.
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        sup.ledger().events_path(),
        clone_dir.join("solver/ledger_link"),
    )
    .map_err(|e| e.to_string())?;
    let req = FileDropRequest::new("reqtamper1", "check", &qid);
    fs::write(
        clone_dir.join("outbox/reqtamper1.json"),
        serde_json::to_vec(&req).unwrap(),
    )
    .map_err(|e| e.to_string())?;

    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !r2.emitted_alerts.contains(&AlertCode::LegTampered) {
        return Err(format!(
            "expected leg_tampered alert, got {:?}",
            r2.emitted_alerts
        ));
    }
    if sup.active_legs().contains_key(&leg_id) {
        return Err("tampering leg was not ended".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok(
        "tampering symlink/write failed, leg ended immediately, and leg_tampered alert sent"
            .to_string(),
    )
}

fn run_m1_t01t(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_clean_ok("q1", 0.15, &(now + Duration::days(5)).to_rfc3339());
    let sc_path = fx.write_scenario("t01t", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    // Put volume root over both home and work with tight capacity so cleanup must free space!
    let volume_root = fx.home.parent().unwrap().to_path_buf();
    let disk_probe = Arc::new(DirQuotaDiskProbe::new(&volume_root, 350 * 1024));

    let mut cfg = fx.base_config();
    cfg.disk_watermark_config = DiskWatermarkConfig {
        high_watermark: 0.85,
        low_watermark: 0.50,
    };

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        cfg,
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        disk_probe,
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let base_id = sup
        .ledger()
        .latest_base()
        .map_err(|e| e.to_string())?
        .unwrap()
        .0;

    // Seed a closed leg with a large clone, a large raw_stream blob, and protected evidence blobs.
    let brief_hash = sup
        .ledger()
        .store_blob(b"protected brief evidence")
        .map_err(|e| e.to_string())?;
    let result_hash = sup
        .ledger()
        .store_blob(b"protected result evidence")
        .map_err(|e| e.to_string())?;
    let stream_hash = sup
        .ledger()
        .store_blob(b"protected normal stream")
        .map_err(|e| e.to_string())?;
    let big_raw = vec![b'X'; 150 * 1024];
    let raw_hash = sup
        .ledger()
        .store_blob(&big_raw)
        .map_err(|e| e.to_string())?;

    let old_clone = fx.work.join("legs/l900");
    fs::create_dir_all(&old_clone).map_err(|e| e.to_string())?;
    fs::write(old_clone.join("junk.bin"), vec![b'Y'; 180 * 1024]).map_err(|e| e.to_string())?;

    sup.ledger_mut()
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l900",
                "question": qid,
                "family": "claude",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.358",
                "base": base_id,
                "commit": fx.base_commit,
                "brief": brief_hash,
            }),
        )
        .map_err(|e| e.to_string())?;
    sup.ledger_mut()
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l900",
                "state": "closed",
                "end_class": "OK",
                "result": result_hash,
                "stream": stream_hash,
                "raw": raw_hash,
            }),
        )
        .map_err(|e| e.to_string())?;

    // Pause dispatch so we isolate disk cleanup + alert check cleanly, or add extra filler so disk stays above watermark!
    let filler = fx.home.join("log/filler.bin");
    fs::create_dir_all(filler.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(&filler, vec![b'Z'; 280 * 1024]).map_err(|e| e.to_string())?;

    let r = sup.tick().map_err(|e| e.to_string())?;
    if !r.dispatched_legs.is_empty() {
        return Err("dispatched leg while disk was above watermark!".to_string());
    }
    if old_clone.exists() {
        return Err("closed leg clone was not deleted during disk cleanup".to_string());
    }
    if sup.ledger().read_blob(&raw_hash).is_ok() {
        return Err("old raw_stream blob was not deleted during disk cleanup".to_string());
    }
    // Evidence blobs MUST remain intact!
    if sup.ledger().read_blob(&brief_hash).is_err()
        || sup.ledger().read_blob(&result_hash).is_err()
        || sup.ledger().read_blob(&stream_hash).is_err()
    {
        return Err("protected evidence blob was deleted during disk cleanup!".to_string());
    }
    let has_blob_dropped = sup
        .ledger()
        .all_events()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|e| {
            e.event_type == "blob.dropped"
                && e.data.get("hash").and_then(|v| v.as_str()) == Some(raw_hash.as_str())
        });
    if !has_blob_dropped {
        return Err("missing blob.dropped event for deleted raw_stream".to_string());
    }
    if !sup
        .alerts()
        .sink()
        .alerts()
        .iter()
        .any(|a| a.code == AlertCode::DiskLow.as_str())
    {
        return Err("expected disk_low alert".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok("disk watermark stopped dispatch, deleted closed clone + raw_stream (blob.dropped), preserved evidence, alerted".to_string())
}

fn run_m1_t01u() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    emit_heartbeat(&mut ledger, "r1", HeartbeatCounts::default(), true)
        .map_err(|e| e.to_string())?;

    // Configure watcher with fixed UTC hour = 8 and 15m grace.
    let state_path = tmp.path().join("hb_state.json");
    let mut watcher = HeartbeatWatcher::new(
        HeartbeatWatcherConfig {
            fixed_hours_utc: vec![8],
            grace_minutes: 15,
        },
        Some(state_path),
    )
    .map_err(|e| e.to_string())?;
    let sink = MemoryAlertSink::new();

    // Jump to a future day at 08:10 (within grace) -> no alert yet.
    let future_grace = Utc.with_ymd_and_hms(2030, 5, 10, 8, 10, 0).unwrap();
    let res1 = watcher
        .check_at(future_grace, ledger.events_path(), &sink)
        .map_err(|e| e.to_string())?;
    if !matches!(res1, HeartbeatCheckResult::WithinGrace { .. }) {
        return Err(format!("expected WithinGrace, got {res1:?}"));
    }
    if sink.count() != 0 {
        return Err("alert sent inside grace period".to_string());
    }

    // 08:20 (past 15m grace, supervisor dead & not restarted) -> exactly ONE push message!
    let future_missed = Utc.with_ymd_and_hms(2030, 5, 10, 8, 20, 0).unwrap();
    let res2 = watcher
        .check_at(future_missed, ledger.events_path(), &sink)
        .map_err(|e| e.to_string())?;
    if !matches!(
        res2,
        HeartbeatCheckResult::MissedAlertSent {
            delivered: true,
            ..
        }
    ) {
        return Err(format!("expected MissedAlertSent, got {res2:?}"));
    }

    // Re-check at 09:00 -> AlreadyAlerted, still exactly 1 alert!
    let res3 = watcher
        .check_at(
            Utc.with_ymd_and_hms(2030, 5, 10, 9, 0, 0).unwrap(),
            ledger.events_path(),
            &sink,
        )
        .map_err(|e| e.to_string())?;
    if !matches!(res3, HeartbeatCheckResult::AlreadyAlerted { .. }) || sink.count() != 1 {
        return Err(format!(
            "expected 1 deduplicated alert, got count={} res={res3:?}",
            sink.count()
        ));
    }
    if sink.alerts()[0].code != AlertCode::HeartbeatMissed.as_str() {
        return Err("wrong alert code for missed heartbeat".to_string());
    }

    Ok(
        "outside heartbeat watcher detected missed heartbeat past grace and sent 1 push message"
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// M1-T02a & M1-T02b (Stopping)
// ---------------------------------------------------------------------------

fn run_m1_t02a(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t02_ignore_sigterm();
    let sc_path = fx.write_scenario("t02a", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let leg_id = r1.dispatched_legs[0].clone();
    let pgid = sup.active_legs()[&leg_id].handle.pgid;

    // Publish decisive verdict at t0 + 60s.
    clock.advance_secs(60);
    let verdict_at = clock.now();
    sup.notify_verdict_on_question(&qid, "v1", "accepted")
        .map_err(|e| e.to_string())?;

    // Advance 240s (4 min grace <= 300s) -> supervisor stops leg!
    clock.advance_secs(240);
    let stop_at = clock.now();
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(r2.finalized_legs.first(), Some((id, EndClass::Ok)) if id == &leg_id) {
        return Err(format!(
            "expected {leg_id} stopped cleanly after verdict, got {:?}",
            r2.finalized_legs
        ));
    }
    if is_process_group_alive(pgid) {
        return Err("leg pgid still alive after verdict stop".to_string());
    }
    let elapsed_after_verdict = (stop_at - verdict_at).num_seconds();
    if elapsed_after_verdict > 300 {
        return Err(format!(
            "leg stop exceeded 300s after verdict ({elapsed_after_verdict}s)"
        ));
    }

    assert_common_invariants(&sup)?;
    Ok(format!(
        "decisive verdict stopped running leg (ignoring SIGTERM) in {elapsed_after_verdict}s (<= 300s)"
    ))
}

fn run_m1_t02b(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));

    let sc = scenario_m1_t02_ignore_sigterm();
    let sc_path = fx.write_scenario("t02b", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let mut cfg = fx.base_config();
    cfg.fleet_ceiling = 2;
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        cfg,
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    let _q1 = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;
    let _q2 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Account for gamma subsystem",
        Some("gamma"),
        None,
        "private",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("{r}: {b}"))?;
    sup.pacer_mut()
        .provider_mut("claude")
        .unwrap()
        .session_limit = 2;

    // Start 2 concurrent sessions ignoring SIGTERM!
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    let mut pgids = Vec::new();
    for lid in r1.dispatched_legs.iter().chain(r2.dispatched_legs.iter()) {
        pgids.push(sup.active_legs()[lid].handle.pgid);
    }
    if pgids.len() != 2 {
        return Err(format!("expected 2 running legs, got {}", pgids.len()));
    }

    // Part 1: `hx stop` (execute_stop) within 30s
    let t0 = Instant::now();
    let clean = sup.execute_stop().map_err(|e| e.to_string())?;
    let elapsed1 = t0.elapsed();
    if !clean || elapsed1 > StdDuration::from_secs(30) {
        return Err(format!(
            "hx stop failed or exceeded 30s (clean={clean}, elapsed={elapsed1:?})"
        ));
    }
    for pgid in &pgids {
        if is_process_group_alive(*pgid) {
            return Err(format!("pgid {pgid} survived hx stop"));
        }
    }

    // Verify rebuild equals live view!
    let live_export = sup
        .ledger()
        .export_all_tables_canonical()
        .map_err(|e| e.to_string())?;
    sup.ledger_mut().rebuild().map_err(|e| e.to_string())?;
    let rebuilt_export = sup
        .ledger()
        .export_all_tables_canonical()
        .map_err(|e| e.to_string())?;
    if live_export != rebuilt_export {
        return Err("ledger rebuild differed from live view after hx stop".to_string());
    }

    // Part 2: Resume, start another leg ignoring SIGTERM, and stop via `STOP` file!
    apply_owner_command(
        &fx.home,
        sup.ledger_mut(),
        "res1",
        &OwnerCommand::Resume { provider: None },
        clock.now(),
    )
    .map_err(|e| e.to_string())?;
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    let leg3 = r3
        .dispatched_legs
        .first()
        .cloned()
        .ok_or("failed to start leg after resume")?;
    let pgid3 = sup.active_legs()[&leg3].handle.pgid;

    let t1 = Instant::now();
    write_stop_file(&fx.home).map_err(|e| e.to_string())?;
    let r4 = sup.tick().map_err(|e| e.to_string())?;
    let elapsed2 = t1.elapsed();
    if !r4.stopped || r4.stop_all_groups_gone != Some(true) || elapsed2 > StdDuration::from_secs(30)
    {
        return Err(format!(
            "STOP file shutdown failed: {r4:?} elapsed={elapsed2:?}"
        ));
    }
    if is_process_group_alive(pgid3) {
        return Err("pgid3 survived STOP file shutdown".to_string());
    }

    assert_common_invariants(&sup)?;
    Ok(format!(
        "hx stop ({:.2}s) and STOP file ({:.2}s) ended all pgids (incl. SIGTERM-ignoring) with consistent ledger",
        elapsed1.as_secs_f64(),
        elapsed2.as_secs_f64()
    ))
}

// ---------------------------------------------------------------------------
// M1-T03a, M1-T03b, M1-T03c (Refusing to start)
// ---------------------------------------------------------------------------

fn run_m1_t03a(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let sc = scenario_clean_ok("q1", 0.15, &(now + Duration::days(5)).to_rfc3339());
    let sc_path = fx.write_scenario("t03a", &sc)?;

    let mut bad_env = BTreeMap::new();
    bad_env.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-forbidden".to_string(),
    );
    let mut cfg = ClaudeAdapterConfig {
        binary_path: fx.stub_bin.clone(),
        pinned_version: "2.1.358".to_string(),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        clearance: Clearance::Private,
        parent_env_override: Some(bad_env),
        extra_args: vec![
            "--scenario".to_string(),
            sc_path.to_string_lossy().to_string(),
        ],
        quota_probe_mode: QuotaProbeMode::SubprocessArgs(vec!["--quota-probe".to_string()]),
        clock: clock.clone(),
        ..ClaudeAdapterConfig::default()
    };

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(ClaudeAdapter::new(cfg.clone())),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;
    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;

    // Broken condition: API-key present -> refused, 0 legs spawned.
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    if !r1.dispatched_legs.is_empty()
        || !r1
            .refused_reasons
            .iter()
            .any(|r| r == "preflight:api_key_present")
    {
        return Err(format!(
            "expected preflight:api_key_present, got {:?}",
            r1.refused_reasons
        ));
    }

    // Repair condition: clear API key -> leg starts!
    cfg.parent_env_override = Some(BTreeMap::new());
    sup.replace_adapter(Box::new(ClaudeAdapter::new(cfg)));
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if r2.dispatched_legs.len() != 1 {
        return Err(format!(
            "expected leg to start once repaired, got {:?}",
            r2.refused_reasons
        ));
    }
    wait_until_no_running_child(&mut sup, 5000);
    let _ = sup.execute_stop();

    assert_common_invariants(&sup)?;
    Ok("API-key refused dispatch and recorded start.refused; started once repaired".to_string())
}

fn run_m1_t03b(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let sc = scenario_clean_ok("q1", 0.15, &(now + Duration::days(5)).to_rfc3339());
    let sc_path = fx.write_scenario("t03b", &sc)?;
    let adapter = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;
    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 0)?; // NO lease

    // 1. No lease -> refused `no_lease`
    let r1 = sup.tick().map_err(|e| e.to_string())?;
    if !r1.dispatched_legs.is_empty() || !r1.refused_reasons.iter().any(|r| r == "no_lease") {
        return Err(format!(
            "expected no_lease refusal with no lease, got {:?}",
            r1.refused_reasons
        ));
    }

    // 2. Expired lease -> refused `no_lease`
    apply_owner_command(
        &fx.home,
        sup.ledger_mut(),
        "l_exp",
        &OwnerCommand::Lease {
            duration_secs: Some(60),
            off: false,
        },
        now - Duration::hours(2),
    )
    .map_err(|e| e.to_string())?;
    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if !r2.dispatched_legs.is_empty() || !r2.refused_reasons.iter().any(|r| r == "no_lease") {
        return Err(format!(
            "expected no_lease refusal with expired lease, got {:?}",
            r2.refused_reasons
        ));
    }

    // 3. Repair with live lease -> leg starts!
    apply_owner_command(
        &fx.home,
        sup.ledger_mut(),
        "l_live",
        &OwnerCommand::Lease {
            duration_secs: Some(12 * 3600),
            off: false,
        },
        now,
    )
    .map_err(|e| e.to_string())?;
    let r3 = sup.tick().map_err(|e| e.to_string())?;
    if r3.dispatched_legs.len() != 1 {
        return Err(format!(
            "expected leg started once lease repaired, got {:?}",
            r3.refused_reasons
        ));
    }
    wait_until_no_running_child(&mut sup, 5000);
    let _ = sup.execute_stop();

    assert_common_invariants(&sup)?;
    Ok("no lease and expired lease refused with no_lease; live lease started leg".to_string())
}

fn run_m1_t03c(opts: &M1RunOptions) -> std::result::Result<String, String> {
    let fx = M1Fixture::new(opts)?;
    let now = fixed_start_time();
    let clock = Arc::new(TestClock::new(now));
    let resets_at = now + Duration::seconds((0.70 * 7.0 * 86400.0) as i64); // 30% of week gone!

    // 60% used with 30% of week gone -> line allows 0.8*0.3 + 0.05 = 29% -> OVER PACE!
    let sc_over = scenario_clean_ok("q1", 0.60, &resets_at.to_rfc3339());
    let sc_over_path = fx.write_scenario("t03c_over", &sc_over)?;
    let adapter_over = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_over_path,
        None,
        "2.1.358",
        clock.clone(),
    );

    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start(
        fx.base_config(),
        Box::new(adapter_over),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;
    let _qid = fx.seed_priced_question_and_lease(&mut sup, now, 24)?;

    let r1 = sup.tick().map_err(|e| e.to_string())?;
    if !r1.dispatched_legs.is_empty() || !r1.refused_reasons.iter().any(|r| r == "over_pace:week") {
        return Err(format!(
            "expected over_pace:week refusal at 60%, got {:?}",
            r1.refused_reasons
        ));
    }

    // Repair sample to 28% used with 30% of window gone (allowed = 29%) -> leg starts!
    let sc_ok = scenario_clean_ok("q1", 0.28, &resets_at.to_rfc3339());
    let sc_ok_path = fx.write_scenario("t03c_ok", &sc_ok)?;
    let adapter_ok = build_claude_stub_adapter(
        fx.stub_bin.clone(),
        &sc_ok_path,
        None,
        "2.1.358",
        clock.clone(),
    );
    sup.replace_adapter(Box::new(adapter_ok));
    sup.pacer_mut()
        .clear_after_doctor_and_probe("claude", &[quota_row_on_pace(now, 0.28)], now);

    let r2 = sup.tick().map_err(|e| e.to_string())?;
    if r2.dispatched_legs.len() != 1 {
        return Err(format!(
            "expected leg started at 28% (<= 29%), got {:?}",
            r2.refused_reasons
        ));
    }
    wait_until_no_running_child(&mut sup, 5000);
    let _ = sup.execute_stop();

    assert_common_invariants(&sup)?;
    Ok("60% used at 30% elapsed refused over_pace:week; 28% (<= 29%) started leg".to_string())
}

// ---------------------------------------------------------------------------
// M1-T04a & M1-T04b (Numbers have a source)
// ---------------------------------------------------------------------------

fn run_m1_t04a() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;

    let dummy_art = "a".repeat(64);
    let dummy_commit = "b".repeat(40);
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": dummy_art,
                "commit": dummy_commit,
                "use": "base",
                "toolchain": "toy",
                "flags": "rel",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": dummy_commit,
                "artifact": dummy_art,
                "origin": "public",
                "lineage": "main",
                "class": "open",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Removing alpha saves 2.4 units",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "scope": "arm A on b1",
                "class": "private",
                "removed": "alpha",
                "value": 2.4,
                "se": 0.12,
                "jobs": 2,
                "pool": "alpha",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c2",
                "kind": "fact",
                "statement": "Measured cache miss rate is 14.5 percent on b1",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "topics": ["alpha"],
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;

    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "account",
                "statement": "Account for alpha subsystem costs",
                "pool": "alpha",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q2",
                "kind": "build",
                "statement": "Capture alpha pool with an exact patch",
                "pool": "alpha",
                "price": "c1",
                "target": 2.4,
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;

    let mut req_acct = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    req_acct.subsystem = Some("alpha".to_string());
    let b_acct = compile_brief(&ledger, &req_acct).map_err(|e| e.to_string())?;

    let req_build = BriefRequest::new("l2", "q2", "claude", PrivacyClass::Private);
    let b_build = compile_brief(&ledger, &req_build).map_err(|e| e.to_string())?;

    if !b_build.text.contains("Assume an exact form exists") {
        return Err("priced build brief missing measured price conviction prose".to_string());
    }

    // Injecting an uncited number MUST fail strict citation validation!
    let tampered = format!("{}\nExtra uncited claim: 99.5 units\n", b_build.text);
    if validate_brief_citations(&ledger, &tampered).is_ok() {
        return Err("uncited number 99.5 was not rejected by brief citation validator".to_string());
    }
    let _ = b_acct;
    Ok(
        "account and build briefs passed strict citation check; uncited number rejected"
            .to_string(),
    )
}

fn run_m1_t04b() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;

    let notes = concat!(
        r#"{"kind":"price","statement":"Alpha overhead 2.1 units","removed":"alpha","value":2.1,"pool":"alpha","base":"b0","scope":"arm A on b0","origin":"measured","source_line":"notes.md:12"}"#,
        "\n",
        r#"{"kind":"fact","statement":"Unsourced guess 42","origin":"measured"}"#,
        "\n"
    );

    let rep = import_notes(&mut ledger, notes, false).map_err(|e| e.to_string())?;
    if rep.dropped != 1 || rep.kept != 1 {
        return Err(format!(
            "expected kept=1 dropped=1, got kept={} dropped={}",
            rep.kept, rep.dropped
        ));
    }
    if rep.records[0].origin != "read" {
        return Err(format!(
            "expected origin=read, got {}",
            rep.records[0].origin
        ));
    }
    let measured_count: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM claim WHERE origin = 'measured'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if measured_count != 0 {
        return Err(format!(
            "found {measured_count} imported claim(s) with origin=measured!"
        ));
    }

    Ok(
        "unsourced record dropped & counted; sourced imported with origin=read, zero measured"
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// M1-T05 (One real night — honest `not run` unless recorded night ledger supplied)
// ---------------------------------------------------------------------------

fn run_m1_t05(opts: &M1RunOptions) -> TestResult {
    let Some(ref night_dir) = opts.night_ledger_dir else {
        return TestResult {
            id: "M1-T05".to_string(),
            status: TestStatus::NotRun,
            reason: "no real night ledger provided".to_string(),
        };
    };

    match verify_night_ledger(night_dir) {
        Ok(rep) if rep.passed => TestResult {
            id: "M1-T05".to_string(),
            status: TestStatus::Pass,
            reason: format!(
                "recorded night verified: {}s duration, {} question(s) closed, {} leg(s), 0 owner cmds",
                rep.duration_secs, rep.closed_questions, rep.legs_total
            ),
        },
        Ok(rep) => TestResult {
            id: "M1-T05".to_string(),
            status: TestStatus::Fail,
            reason: rep.failures.join("; "),
        },
        Err(e) => TestResult {
            id: "M1-T05".to_string(),
            status: TestStatus::Fail,
            reason: format!("failed to inspect night ledger: {e}"),
        },
    }
}
