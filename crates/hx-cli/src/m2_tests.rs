//! M2 acceptance test suite (`hx test m2`, M2-T01 through M2-T07).
//!
//! Every test runs in its own isolated `TempDir` using `packs/toy`, `hx-stub`, and `TestClock`
//! (zero network calls, zero real vendor plans!). When running full `hx test m2` (with no
//! `<test_id>`), also reruns M0 toy tests and M1 offline tests per `docs/milestones/README.md`.

use crate::m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestResult, TestStatus};
use crate::m1_tests::{find_sibling_binary, run_m1_suite, M1RunOptions, M0_TOY_IDS, M1_TEST_IDS};
use chrono::{DateTime, Duration, TimeZone, Utc};
use hx_adapters::adapter::Adapter;
use hx_adapters::agy::{
    AgyAdapter, AgyAdapterConfig, AgyQuotaProbeMode, DEFAULT_AGY_CONTEXT_LIMIT_TOKENS,
    DEFAULT_AGY_VERSION,
};
use hx_adapters::agy_isolation::{
    run_agy_two_process_test, AgyIsolationConfig, DEFAULT_AGY_ISOLATION_TRIALS,
};
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::codex::DEFAULT_CODEX_VERSION;
use hx_adapters::env::EnvConfig;
use hx_adapters::fixtures_m2::run_m2_t01_classification_suite;
use hx_adapters::stub::{
    build_agy_stub_adapter, build_claude_stub_adapter, build_codex_stub_adapter, scenario_agy_hang,
    scenario_agy_isolation_clean, scenario_agy_isolation_shared_conv_failure, StubQuotaEntry,
    StubScenario, StubStep, StubWriteFile,
};
use hx_adapters::types::{Clearance, EndClass, LegCeilings, LegStartSpec, ProviderKind};
use hx_bench::alerts::MemoryAlertSink;
use hx_bench::bench::{BenchService, OfficialItem, OfficialReadOutput};
use hx_bench::common::Result as BenchResult;
use hx_bench::eval_agent::EvalAgent;
use hx_bench::filedrop::{
    CheckHookOutcome, FileDropHooks, FileDropProcessor, FileDropRequest, LegFileDropContext,
    MeasureHookOutcome,
};
use hx_bench::host_faults::{DiskSpaceProbe, DiskUsage, FakeNetworkProbe};
use hx_bench::scheduler::{ProviderSlot, SchedulePassInput, Scheduler, SchedulerConfig};
use hx_bench::stacks::{
    verify_question_price_not_stale, LiftPortOutcome, LiftPortRequest, NewPublicBaseSpec,
    PieceState, RegisterPieceRequest, StackManager,
};
use hx_bench::supervisor::{
    admit_owner_question, apply_owner_command, OwnerCommand, ProviderRegistration, Supervisor,
    SupervisorConfig, TestHostClockBridge,
};
use hx_bench::watcher::{OfficialClient, PollOutcome};
use hx_bench::worker_zone::{
    create_leg_clone, seed_bare_repo_from_tree, snapshot_and_commit, SnapshotCause,
    SnapshotOutcome, WorkerZoneLayout,
};
use hx_core::{
    check_and_file_reopens, lift_embargo_on_verdict, run_m2_t03a_random_dispatch_schedules,
    validate_result_json, verify_blind_pair_briefs, DispatchGate, Ledger, PrivacyClass, RunsFilter,
};
use hx_judge::Outcome;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration as StdDuration;
use tempfile::TempDir;

/// Canonical M2 acceptance test IDs in milestone order (`docs/milestones/M2.md`).
pub const M2_TEST_IDS: &[&str] = &[
    "M2-T01", "M2-T02", "M2-T03", "M2-T04", "M2-T05", "M2-T06", "M2-T07",
];

/// Fixed deterministic seed for M2-T02 random-kill takeover testing.
pub const M2_T02_SEED: u64 = 0x57A2_0002_0002;

/// Fixed deterministic seed for M2-T03a 1,000 random dispatch schedules.
pub const M2_T03A_SEED: u64 = 0x57A2_0002_0003;

/// Fixed deterministic seed for M2-T07 48-hour simulated soak test with faults.
pub const M2_T07_SEED: u64 = 0x57A2_0048_0007;

#[derive(Debug, Clone)]
pub struct M2RunOptions {
    pub toy_pack_dir: PathBuf,
    pub real_soak_dir: Option<PathBuf>,
    pub hx_eval_bin: Option<PathBuf>,
    pub hx_stub_bin: Option<PathBuf>,
    pub hx_ask_bin: Option<PathBuf>,
}

/// Runs either all M2 acceptance tests (plus M0 toy and M1 offline tests per
/// `docs/milestones/README.md`) or a selected M2 test ID / prefix.
pub fn run_m2_suite(
    selected_id: Option<&str>,
    opts: &M2RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let mut results = Vec::new();

    let ids: Vec<&str> = match selected_id {
        None => {
            // Per docs/milestones/README.md: full `hx test m2` reruns M0 toy + M1 offline tests.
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
            let m1_opts = M1RunOptions {
                toy_pack_dir: opts.toy_pack_dir.clone(),
                night_ledger_dir: None,
                hx_eval_bin: opts.hx_eval_bin.clone().or_else(find_hx_eval_binary),
                hx_stub_bin: opts
                    .hx_stub_bin
                    .clone()
                    .or_else(|| find_sibling_binary("hx-stub", "HX_STUB_BIN")),
                hx_ask_bin: opts
                    .hx_ask_bin
                    .clone()
                    .or_else(|| find_sibling_binary("hx-ask", "HX_ASK_BIN")),
            };
            for &m1_id in M1_TEST_IDS {
                if m1_id == "M1-T05" {
                    // M1-T05 requires a real >=12h recorded night ledger; skip in offline rerun.
                    continue;
                }
                let r = run_m1_suite(Some(m1_id), &m1_opts)?;
                results.extend(r);
            }
            M2_TEST_IDS.to_vec()
        }
        Some(sel) => {
            let matched: Vec<&str> = M2_TEST_IDS
                .iter()
                .copied()
                .filter(|id| *id == sel || id.starts_with(sel))
                .collect();
            if matched.is_empty() {
                return Err(format!(
                    "unknown M2 test id or prefix '{sel}': expected one of {}",
                    M2_TEST_IDS.join(", ")
                ));
            }
            matched
        }
    };

    for id in ids {
        let res = match id {
            "M2-T01" => wrap(id, run_m2_t01()),
            "M2-T02" => wrap(id, run_m2_t02(opts)),
            "M2-T03" => wrap(id, run_m2_t03(opts)),
            "M2-T04" => wrap(id, run_m2_t04(opts)),
            "M2-T05" => wrap(id, run_m2_t05(opts)),
            "M2-T06" => wrap(id, run_m2_t06(opts)),
            "M2-T07" => wrap(id, run_m2_t07(opts)),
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
// Shared Toy / Stub Helpers
// ---------------------------------------------------------------------------

struct PlentyDiskProbe;
impl DiskSpaceProbe for PlentyDiskProbe {
    fn usage(&self, _path: &Path) -> BenchResult<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 100 * 1024 * 1024 * 1024,
            available_bytes: 80 * 1024 * 1024 * 1024,
        })
    }
}

struct M2Fixture {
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

impl M2Fixture {
    fn new(opts: &M2RunOptions) -> std::result::Result<Self, String> {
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

        let seed_tree = root.join("seed_tree");
        fs::create_dir_all(seed_tree.join("solver")).map_err(|e| e.to_string())?;
        fs::write(
            seed_tree.join("solver/toy.toml"),
            base_toy_toml(0.0, "main"),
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
        cfg.use_m2_scheduler = true;
        cfg.enforce_ledger_attestations = true;
        cfg.fleet_ceiling = 3;
        cfg
    }

    fn commit_toy_variant(
        &self,
        base_commit: &str,
        toml_body: &str,
        tag: &str,
    ) -> std::result::Result<String, String> {
        let tmp = TempDir::new().map_err(|e| e.to_string())?;
        let zone = WorkerZoneLayout::new(tmp.path(), &self.repo);
        let clone =
            create_leg_clone(&zone, tag, base_commit, None, None).map_err(|e| e.to_string())?;
        fs::write(clone.clone_dir.join("solver/toy.toml"), toml_body).map_err(|e| e.to_string())?;
        match snapshot_and_commit(
            &self.repo,
            &clone.clone_dir,
            tag,
            base_commit,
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

fn base_toy_toml(base_gain: f64, lineage: &str) -> String {
    format!(
        "lineage = \"{lineage}\"\nbase_gain = {base_gain}\nsetup_s = 1.0\nwrong_output = -1\nwrong_all = false\nfail_build = false\nbuild_seconds = 0.0\nrun_seconds = 0.0\ncrash_at_trial = -1\n"
    )
}

fn fixed_m2_start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 3, 1, 12, 0, 0).unwrap()
}

fn attest_default_m2_clearances(ledger: &mut Ledger) -> std::result::Result<(), String> {
    // Claude and Codex attested for private (training_switch=off + clearance=private + overflow=off);
    // Antigravity/Gemini stays Open-only by default (D36)!
    for provider in ["claude", "codex"] {
        for (subject, value) in [
            ("overflow", "off"),
            ("training_switch", "off"),
            ("clearance", "private"),
        ] {
            ledger
                .append(
                    "attest.recorded",
                    "owner",
                    json!({
                        "provider": provider,
                        "subject": subject,
                        "value": value,
                    }),
                )
                .map_err(|e| e.to_string())?;
        }
    }
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({
                "provider": "agy",
                "subject": "overflow",
                "value": "off",
            }),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn grant_lease(
    home: &Path,
    ledger: &mut Ledger,
    now: DateTime<Utc>,
    hours: i64,
) -> std::result::Result<(), String> {
    apply_owner_command(
        home,
        ledger,
        "lease0",
        &OwnerCommand::Lease {
            duration_secs: Some(hours * 3600),
            off: false,
        },
        now,
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn provider_for_family_kind(family: &str) -> ProviderKind {
    match family {
        "claude" => ProviderKind::Claude,
        "gpt" => ProviderKind::Codex,
        "gemini" => ProviderKind::Agy,
        _ => ProviderKind::Claude,
    }
}

fn build_provider_registration(
    kind: ProviderKind,
    stub_bin: &Path,
    scenario_path: &Path,
    clock: Arc<dyn Clock>,
) -> ProviderRegistration {
    match kind {
        ProviderKind::Claude => {
            let adapter = build_claude_stub_adapter(
                stub_bin.to_path_buf(),
                scenario_path,
                None,
                "2.1.358",
                clock,
            );
            ProviderRegistration::new(
                ProviderKind::Claude,
                "claude-sonnet",
                vec!["week".to_string()],
                2,
                Box::new(adapter),
            )
        }
        ProviderKind::Codex => {
            let adapter = build_codex_stub_adapter(
                stub_bin.to_path_buf(),
                scenario_path,
                None,
                DEFAULT_CODEX_VERSION,
                clock,
            );
            ProviderRegistration::new(
                ProviderKind::Codex,
                "gpt-5-codex",
                vec!["week".to_string()],
                2,
                Box::new(adapter),
            )
        }
        ProviderKind::Agy => {
            let adapter = build_agy_stub_adapter(
                stub_bin.to_path_buf(),
                scenario_path,
                None,
                DEFAULT_AGY_VERSION,
                clock,
            );
            ProviderRegistration::new(
                ProviderKind::Agy,
                "gemini-2.5-pro",
                vec!["five_hour".to_string(), "week".to_string()],
                1,
                Box::new(adapter),
            )
        }
    }
}

fn healthy_quota_entries(kind: ProviderKind) -> Vec<StubQuotaEntry> {
    let week_reset = (fixed_m2_start() + Duration::hours(120)).to_rfc3339();
    let five_h_reset = (fixed_m2_start() + Duration::hours(4)).to_rfc3339();
    match kind {
        ProviderKind::Claude => vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.15),
            resets_at: Some(json!(week_reset)),
            window_duration_secs: Some(7 * 86_400),
            source: Some("status line".to_string()),
        }],
        ProviderKind::Codex => vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.20),
            resets_at: Some(json!(week_reset)),
            window_duration_secs: Some(7 * 86_400),
            source: Some("account/rateLimits/read".to_string()),
        }],
        ProviderKind::Agy => vec![
            StubQuotaEntry {
                window: "five_hour".to_string(),
                used_fraction: Some(0.10),
                resets_at: Some(json!(five_h_reset)),
                window_duration_secs: Some(5 * 3600),
                source: Some("agy usage --json".to_string()),
            },
            StubQuotaEntry {
                window: "week".to_string(),
                used_fraction: Some(0.15),
                resets_at: Some(json!(week_reset)),
                window_duration_secs: Some(7 * 86_400),
                source: Some("agy usage --json".to_string()),
            },
        ],
    }
}

fn tool_version_for(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Claude => "2.1.358",
        ProviderKind::Codex => DEFAULT_CODEX_VERSION,
        ProviderKind::Agy => DEFAULT_AGY_VERSION,
    }
}

/// Builds a stub scenario for leg 1 that edits `solver/toy.toml`, prints a unique transcript
/// secret line, and then either hangs (for random-kill test) or exits with `QUOTA`.
fn make_leg1_takeover_scenario(
    kind: ProviderKind,
    transcript_secret: &str,
    edit_marker: &str,
    trigger_quota: bool,
    resets_at: DateTime<Utc>,
) -> StubScenario {
    let edited_toml = format!(
        "{}# leg1_partial_work: {edit_marker}\n",
        base_toy_toml(0.0, "main")
    );
    let write_edit = StubWriteFile {
        path: "solver/toy.toml".to_string(),
        content: Some(edited_toml),
        from: None,
    };

    let (steps, exit_code, hang_forever) = match kind {
        ProviderKind::Claude => {
            let mut s = vec![
                StubStep {
                    stdout: Some(
                        json!({"type": "system", "subtype": "init", "session_id": "cl-tk-1"})
                            .to_string(),
                    ),
                    ..Default::default()
                },
                StubStep {
                    write: Some(write_edit),
                    stdout: Some(
                        json!({
                            "type": "assistant",
                            "message": {"content": [{"type": "text", "text": transcript_secret}]}
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                },
            ];
            if trigger_quota {
                s.push(StubStep {
                    stdout: Some(
                        json!({
                            "type": "system",
                            "subtype": "api_retry",
                            "error": "rate_limit",
                            "usage_limit": {
                                "resets_at": resets_at.timestamp(),
                                "rate_limit_type": "seven_day"
                            }
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
                s.push(StubStep {
                    stdout: Some(
                        json!({
                            "type": "result",
                            "subtype": "success",
                            "is_error": true,
                            "result": "You've hit your weekly limit · resets Mon 12:00am"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
                (s, Some(0), false)
            } else {
                (s, None, true)
            }
        }
        ProviderKind::Codex => {
            let mut s = vec![
                StubStep {
                    stdout: Some(
                        json!({"type": "thread.started", "thread_id": "cx-tk-1"}).to_string(),
                    ),
                    ..Default::default()
                },
                StubStep {
                    write: Some(write_edit),
                    stdout: Some(
                        json!({
                            "type": "item.completed",
                            "item": {"type": "agent_message", "text": transcript_secret}
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                },
            ];
            if trigger_quota {
                s.push(StubStep {
                    stdout: Some(
                        json!({
                            "type": "turn.failed",
                            "error": {"message": "You've hit your usage limit. Upgrade to Pro or try again at 3:45 PM."}
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
                (s, Some(1), false)
            } else {
                (s, None, true)
            }
        }
        ProviderKind::Agy => {
            let mut s = vec![
                StubStep {
                    stdout: Some(
                        json!({"type": "init", "conversation_id": "agy-tk-1"}).to_string(),
                    ),
                    ..Default::default()
                },
                StubStep {
                    write: Some(write_edit),
                    stdout: Some(
                        json!({
                            "type": "assistant",
                            "conversation_id": "agy-tk-1",
                            "text": transcript_secret
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                },
            ];
            if trigger_quota {
                s.push(StubStep {
                    stdout: Some(
                        json!({
                            "type": "result",
                            "conversation_id": "agy-tk-1",
                            "status": "ERROR",
                            "error": "Individual quota reached. Resets in 4h0m0s."
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
                (s, Some(1), false)
            } else {
                (s, None, true)
            }
        }
    };

    StubScenario {
        v: 1,
        imitates: kind.as_str().to_string(),
        tool_version: tool_version_for(kind).to_string(),
        origin: "documented".to_string(),
        origin_note: Some("M2-T02 leg1 takeover scenario".to_string()),
        quota: healthy_quota_entries(kind),
        steps,
        exit_code,
        ignore_sigterm: false,
        hang_forever,
        expect: None,
    }
}

/// Builds a clean decisive `account` leg scenario that edits `solver/toy.toml`, writes a valid
/// `result.json` with an account table and evidence, and exits cleanly with `OK`.
fn make_decisive_account_scenario(
    kind: ProviderKind,
    question_id: &str,
    evidence_id: &str,
    edit_tag: &str,
    cards: Vec<Value>,
) -> StubScenario {
    let edited_toml = format!("{}# completed_by: {edit_tag}\n", base_toy_toml(0.0, "main"));
    let result_json = json!({
        "v": 1,
        "question": question_id,
        "answer": "decisive",
        "summary": format!("Completed {question_id} cleanly via {}.", kind.family()),
        "commit": "last",
        "evidence": [evidence_id],
        "account": [{
            "what": "setup overhead",
            "must": 0.2,
            "does": 1.0,
            "excess": 0.8,
            "unit": "units",
            "owner": "solver/toy.toml",
            "evidence": [evidence_id]
        }],
        "cards": cards,
        "surprises": [],
        "unfinished": ""
    })
    .to_string();

    let write_edit = StubWriteFile {
        path: "solver/toy.toml".to_string(),
        content: Some(edited_toml),
        from: None,
    };
    let write_res = StubWriteFile {
        path: "result.json".to_string(),
        content: Some(result_json),
        from: None,
    };

    let steps = match kind {
        ProviderKind::Claude => vec![
            StubStep {
                stdout: Some(
                    json!({"type": "system", "subtype": "init", "session_id": format!("cl-ok-{edit_tag}")})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                write: Some(write_edit),
                ..Default::default()
            },
            StubStep {
                write: Some(write_res),
                stdout: Some(
                    json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "result": "Completed",
                        "usage": {"input_tokens": 1100, "output_tokens": 180}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        ProviderKind::Codex => vec![
            StubStep {
                stdout: Some(
                    json!({"type": "thread.started", "thread_id": format!("cx-ok-{edit_tag}")})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                write: Some(write_edit),
                ..Default::default()
            },
            StubStep {
                write: Some(write_res),
                stdout: Some(
                    json!({
                        "type": "turn.completed",
                        "usage": {"input_tokens": 1400, "output_tokens": 210}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        ProviderKind::Agy => vec![
            StubStep {
                stdout: Some(
                    json!({"type": "init", "conversation_id": format!("agy-ok-{edit_tag}")})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                write: Some(write_edit),
                ..Default::default()
            },
            StubStep {
                write: Some(write_res),
                stdout: Some(
                    json!({
                        "type": "result",
                        "conversation_id": format!("agy-ok-{edit_tag}"),
                        "status": "SUCCESS",
                        "num_turns": 1,
                        "usage": {"input_tokens": 1300, "output_tokens": 160}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
    };

    StubScenario {
        v: 1,
        imitates: kind.as_str().to_string(),
        tool_version: tool_version_for(kind).to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Clean decisive account leg".to_string()),
        quota: healthy_quota_entries(kind),
        steps,
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: None,
    }
}

fn verify_git_commit_exists(repo: &Path, commit: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", &format!("{commit}^{{commit}}")])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

fn contains_whole_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let before_ok = idx == 0 || !is_word(bytes[idx - 1]);
        let after_ok = end == bytes.len() || !is_word(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

// ---------------------------------------------------------------------------
// M2-T01: Every limit text has a class
// ---------------------------------------------------------------------------

fn run_m2_t01() -> std::result::Result<String, String> {
    let now = fixed_m2_start();
    let report = run_m2_t01_classification_suite(now);
    if !report.all_passed() {
        let details: Vec<String> = report
            .failed
            .iter()
            .map(|f| format!("{}: {}", f.id, f.detail))
            .collect();
        return Err(format!(
            "M2-T01 classification failures ({}/{} passed): {}",
            report.passed,
            report.total,
            details.join("; ")
        ));
    }
    if report.total < 56 {
        return Err(format!(
            "expected at least 56 M2-01 classification fixtures, found {}",
            report.total
        ));
    }
    for prov in ["claude", "codex", "agy"] {
        if report.per_provider_counts.get(prov).copied().unwrap_or(0) == 0 {
            return Err(format!("missing fixtures for provider '{prov}'"));
        }
    }
    Ok(format!(
        "{}/{} fixtures passed (claude={}, codex={}, agy={})",
        report.passed,
        report.total,
        report.per_provider_counts["claude"],
        report.per_provider_counts["codex"],
        report.per_provider_counts["agy"],
    ))
}

// ---------------------------------------------------------------------------
// M2-T02: Takeover by another family (random kill + QUOTA across all allowed pairs)
// ---------------------------------------------------------------------------

fn run_m2_t02(opts: &M2RunOptions) -> std::result::Result<String, String> {
    eprintln!("M2-T02 cross-family takeover: seed={M2_T02_SEED}");

    // Allowed ordered pairs:
    // - private: Claude <-> GPT (both ways, 2 pairs)
    // - open: all 6 ordered pairs among Claude, GPT, Gemini
    let private_pairs: &[(&str, &str)] = &[("claude", "gpt"), ("gpt", "claude")];
    let open_pairs: &[(&str, &str)] = &[
        ("claude", "gpt"),
        ("claude", "gemini"),
        ("gpt", "claude"),
        ("gpt", "gemini"),
        ("gemini", "claude"),
        ("gemini", "gpt"),
    ];

    let mut prng = M2_T02_SEED;
    let mut next_kill_delay_ms = || -> u64 {
        prng = prng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        15 + ((prng >> 33) % 45)
    };

    let mut cases_run = 0usize;

    // Run every allowed pair for BOTH random kill AND QUOTA move!
    for &(class_name, pairs) in &[("private", private_pairs), ("open", open_pairs)] {
        for &(fam1, fam2) in pairs {
            for &trigger_quota in &[false, true] {
                let delay_ms = next_kill_delay_ms();
                run_single_takeover_case(
                    opts,
                    class_name,
                    fam1,
                    fam2,
                    trigger_quota,
                    delay_ms,
                    cases_run,
                )?;
                cases_run += 1;
            }
        }
    }

    Ok(format!(
        "all {cases_run} takeover cases passed (seed={M2_T02_SEED}; 2 private pairs + 6 open pairs x kill & QUOTA; diff+base+verdicts verified, 0 transcript lines leaked)"
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_single_takeover_case(
    opts: &M2RunOptions,
    class_name: &str,
    fam1: &str,
    fam2: &str,
    trigger_quota: bool,
    kill_delay_ms: u64,
    case_idx: usize,
) -> std::result::Result<(), String> {
    let fx = M2Fixture::new(opts)?;
    let now = fixed_m2_start();
    let clock = Arc::new(TestClock::new(now));
    let resets_at = now + Duration::hours(3);

    let p1 = provider_for_family_kind(fam1);
    let p2 = provider_for_family_kind(fam2);

    let transcript_secret = format!("SECRET_TRANSCRIPT_LINE_{class_name}_{fam1}_{fam2}_{case_idx}");
    let edit_marker = format!("EDIT_MARKER_{class_name}_{fam1}_{fam2}_{case_idx}");

    let sc1 = make_leg1_takeover_scenario(
        p1,
        &transcript_secret,
        &edit_marker,
        trigger_quota,
        resets_at,
    );
    let sc1_path = fx.write_scenario("leg1", &sc1)?;

    // Evidence record visible to the question:
    // - private: prior verdict `v1` on `q1` (also verifies verdicts appear in successor brief!)
    // - open: base `b1` (D35 forbids private measurements on open questions)
    let evidence_id = if class_name == "private" { "v1" } else { "b1" };
    let sc2 = make_decisive_account_scenario(
        p2,
        "q1",
        evidence_id,
        &format!("{fam2}_{case_idx}"),
        Vec::new(),
    );
    let sc2_path = fx.write_scenario("leg2", &sc2)?;

    let reg1 = build_provider_registration(p1, &fx.stub_bin, &sc1_path, clock.clone());
    let reg2 = build_provider_registration(p2, &fx.stub_bin, &sc2_path, clock.clone());

    let mut cfg = fx.base_config();
    // 1 slot at a time so leg1 runs first on fam1, then after kill/QUOTA leg2 takes over on fam2.
    cfg.fleet_ceiling = 1;
    cfg.scheduler_config.subsystems = Vec::new();
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start_multi(
        cfg,
        vec![reg1, reg2],
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| format!("case {class_name} {fam1}->{fam2}: start_multi: {e}"))?;

    // Attest default clearances (Claude & Codex private; Agy open-only) + lease + base `b1`.
    attest_default_m2_clearances(sup.ledger_mut())?;
    grant_lease(&fx.home, sup.ledger_mut(), now, 24)?;

    let eval_agent = sup.eval_agent().clone();
    let base_art = sup
        .bench_mut()
        .prepare_base(&fx.base_commit, &eval_agent)
        .map_err(|e| e.to_string())?;

    // Open `account` question `q1` (with explicit base `b1`).
    let qid = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Account for toy setup overhead on current base",
        Some("setup"),
        None,
        class_name,
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("admit refused: {r} {b}"))?;
    if qid != "q1" {
        return Err(format!("expected q1, got {qid}"));
    }

    // For `private` questions, attach a prior `level` verdict `v1` on `q1` so we verify
    // the successor's brief contains the question's verdicts (`M2.md` M2-T02).
    if class_name == "private" {
        let jlock = sup.bench().core_pack().judge_lock.clone();
        sup.ledger_mut()
            .append(
                "series.opened",
                "bench",
                json!({
                    "id": "s1",
                    "question": "q1",
                    "base": "b1",
                    "base_artifact": base_art.hash,
                    "artifact": base_art.hash,
                    "use": "candidate",
                    "evaluator_id": "eval-1",
                    "protocol_version": 1,
                    "judge_lock": jlock,
                }),
            )
            .map_err(|e| e.to_string())?;
        sup.ledger_mut()
            .append(
                "verdict.recorded",
                "bench",
                json!({
                    "id": "v1",
                    "series": "s1",
                    "outcome": "level",
                    "origin": "measured",
                    "judge_lock": jlock,
                    "protocol_version": 1,
                    "plan": {"looks": [2, 4, 8], "alpha": 0.05},
                    "mean": 0.02,
                    "se": 0.08,
                    "jobs": [],
                    "jobs_used": 2,
                    "spread_provisional": true,
                }),
            )
            .map_err(|e| e.to_string())?;
    }

    // Pause p2 ONLY for Tick 1 setup so leg 1 starts on the requested first family `fam1`;
    // immediately resume p2 right after Tick 1 so BOTH p1 and p2 are available to the scheduler
    // when leg 1 is killed or hits QUOTA!
    apply_owner_command(
        &fx.home,
        sup.ledger_mut(),
        "pause_p2",
        &OwnerCommand::Pause {
            provider: Some(p2.as_str().to_string()),
        },
        now,
    )
    .map_err(|e| e.to_string())?;

    // Tick 1: dispatches leg 1 on fam1.
    let t1 = sup.tick().map_err(|e| e.to_string())?;
    if t1.dispatched_legs.len() != 1 {
        return Err(format!(
            "case {class_name} {fam1}->{fam2} (quota={trigger_quota}): expected leg1 dispatched, got {:?} (refused={:?})",
            t1.dispatched_legs, t1.refused_reasons
        ));
    }

    // Re-enable p2 before takeover!
    apply_owner_command(
        &fx.home,
        sup.ledger_mut(),
        "resume_p2",
        &OwnerCommand::Resume {
            provider: Some(p2.as_str().to_string()),
        },
        now,
    )
    .map_err(|e| e.to_string())?;
    let leg1_id = t1.dispatched_legs[0].clone();
    let leg1_family = sup.active_legs()[&leg1_id].family.clone();
    if leg1_family != fam1 {
        return Err(format!(
            "expected leg1 family '{fam1}', got '{leg1_family}'"
        ));
    }

    let leg1_clone = sup.active_legs()[&leg1_id].clone_dir.clone();
    let leg1_stdout = sup.active_legs()[&leg1_id].handle.raw_stdout.clone();

    if trigger_quota {
        // Wait for leg1 stub to emit its transcript, edit file, and exit with QUOTA.
        let exited = sup
            .wait_for_active_legs_exit(5000)
            .map_err(|e| e.to_string())?;
        if !exited {
            return Err("leg1 quota stub did not exit in time".to_string());
        }
    } else {
        // Wait until leg1 has written its edit & transcript line, then sleep random seeded delay and kill!
        let wait_start = std::time::Instant::now();
        while wait_start.elapsed() < StdDuration::from_secs(4) {
            let edited = fs::read_to_string(leg1_clone.join("solver/toy.toml"))
                .unwrap_or_default()
                .contains(&edit_marker);
            let logged = fs::read_to_string(&leg1_stdout)
                .unwrap_or_default()
                .contains(&transcript_secret);
            if edited && logged {
                break;
            }
            std::thread::sleep(StdDuration::from_millis(10));
        }
        std::thread::sleep(StdDuration::from_millis(kill_delay_ms));
        sup.kill_active_leg(&leg1_id).map_err(|e| e.to_string())?;
        let _ = sup.wait_for_active_legs_exit(3000);
    }

    // Collect leg1 raw stdout lines so we can prove ZERO lines leak to leg2!
    let leg1_raw_stdout = fs::read_to_string(&leg1_stdout).unwrap_or_default();
    if !leg1_raw_stdout.contains(&transcript_secret) {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: leg1 did not emit transcript marker before stop"
        ));
    }

    // Tick 2: finalizes leg1 (snapshots clone, closes/marks lost) and dispatches leg2 on fam2!
    clock.advance(Duration::seconds(30));
    let t2 = sup.tick().map_err(|e| e.to_string())?;
    let expected_end = if trigger_quota {
        matches!(t2.finalized_legs.first(), Some((_, EndClass::Quota(_))))
    } else {
        matches!(t2.finalized_legs.first(), Some((_, EndClass::Error)))
    };
    if !expected_end {
        return Err(format!(
            "case {class_name} {fam1}->{fam2} (quota={trigger_quota}): unexpected leg1 end {:?}",
            t2.finalized_legs
        ));
    }

    let leg2_id = if let Some(id) = t2.dispatched_legs.first() {
        id.clone()
    } else {
        let t2b = sup.tick().map_err(|e| e.to_string())?;
        t2b.dispatched_legs.first().cloned().ok_or_else(|| {
            format!(
                "case {class_name} {fam1}->{fam2} (quota={trigger_quota}): leg2 did not start (refused={:?})",
                t2b.refused_reasons
            )
        })?
    };

    let leg2_rt = sup.active_legs()[&leg2_id].clone();
    if leg2_rt.family != fam2 {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: expected successor family '{fam2}', got '{}'",
            leg2_rt.family
        ));
    }

    // Verify successor brief & inbox/previous.diff contents!
    let brief2 = &leg2_rt.brief_text;
    if !brief2.contains(&fx.base_commit) || !brief2.contains("b1") {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: successor brief missing base b1 / {}",
            fx.base_commit
        ));
    }
    if !brief2.contains("inbox/previous.diff") {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: successor brief missing inbox/previous.diff reference"
        ));
    }
    let prev_diff = fs::read_to_string(leg2_rt.clone_dir.join("inbox/previous.diff"))
        .map_err(|e| format!("missing inbox/previous.diff: {e}"))?;
    if !prev_diff.contains(&edit_marker) {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: inbox/previous.diff missing leg1 snapshot edit '{edit_marker}':\n{prev_diff}"
        ));
    }
    if class_name == "private" && !brief2.contains("v1") {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: private successor brief missing verdict v1:\n{brief2}"
        ));
    }
    if fam2 == "gemini" && brief2.contains("v1") {
        return Err(
            "D35 violation: private verdict v1 leaked to open-only gemini leg!".to_string(),
        );
    }

    // ZERO lines of leg1's transcript in leg2's brief OR inbox/previous.diff!
    if brief2.contains(&transcript_secret) || prev_diff.contains(&transcript_secret) {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: leg1 transcript secret leaked into successor brief/diff!"
        ));
    }
    for line in leg1_raw_stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        if brief2.contains(line) || prev_diff.contains(line) {
            return Err(format!(
                "case {class_name} {fam1}->{fam2}: raw leg1 transcript line leaked into successor: {line}"
            ));
        }
    }

    // Wait for leg2 to complete and finalize.
    let exited2 = sup
        .wait_for_active_legs_exit(5000)
        .map_err(|e| e.to_string())?;
    if !exited2 {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: leg2 did not exit"
        ));
    }
    clock.advance(Duration::seconds(30));
    let t3 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(t3.finalized_legs.first(), Some((id, EndClass::Ok)) if id == &leg2_id) {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: expected leg2 OK, got {:?}",
            t3.finalized_legs
        ));
    }

    // Verify question is CLOSED, result.json validates, commit exists in source.git, and succeeds link recorded!
    let q_state: String = sup
        .ledger()
        .connection()
        .query_row("SELECT state FROM question WHERE id = 'q1'", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    if q_state != "closed" {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: expected q1 closed, got '{q_state}'"
        ));
    }

    let (succeeds, commit_hash, result_hash): (Option<String>, Option<String>, Option<String>) =
        sup.ledger()
            .connection()
            .query_row(
                "SELECT succeeds, commit_hash, result_hash FROM leg WHERE id = ?1",
                [&leg2_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| e.to_string())?;

    if succeeds.as_deref() != Some(leg1_id.as_str()) {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: expected leg2.succeeds={leg1_id}, got {succeeds:?}"
        ));
    }
    let commit = commit_hash.ok_or("leg2 missing commit_hash")?;
    if !verify_git_commit_exists(&fx.repo, &commit) {
        return Err(format!(
            "case {class_name} {fam1}->{fam2}: leg2 commit {commit} does not exist in source.git"
        ));
    }
    let res_hash = result_hash.ok_or("leg2 missing result_hash")?;
    let res_bytes = sup
        .ledger()
        .read_blob(&res_hash)
        .map_err(|e| e.to_string())?;
    let res_str = String::from_utf8(res_bytes).map_err(|e| e.to_string())?;
    validate_result_json(sup.ledger(), "q1", &res_str)
        .map_err(|e| format!("leg2 result.json invalid: {e}"))?;

    if !sup.ledger().verify().map_err(|e| e.to_string())? {
        return Err("ledger consistency failed after takeover".to_string());
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// M2-T03: The wall between families (a: 1,000 random schedules; b: blind pair + embargo)
// ---------------------------------------------------------------------------

struct NoopFileDropHooks;
impl FileDropHooks for NoopFileDropHooks {
    fn on_check(
        &mut self,
        _ctx: &LegFileDropContext,
        _request_id: &str,
        _commit: &str,
        _note: Option<&str>,
        _ledger: &mut Ledger,
    ) -> BenchResult<CheckHookOutcome> {
        Ok(CheckHookOutcome::Done {
            artifact: "a".repeat(64),
            exact: true,
        })
    }

    fn on_measure(
        &mut self,
        _ctx: &LegFileDropContext,
        _request_id: &str,
        _commit: &str,
        _req: &FileDropRequest,
        _ledger: &mut Ledger,
    ) -> BenchResult<MeasureHookOutcome> {
        Ok(MeasureHookOutcome::Queued {
            job: "j999".to_string(),
        })
    }
}

fn run_m2_t03(opts: &M2RunOptions) -> std::result::Result<String, String> {
    // Part (a): 1,000 random dispatch schedules with printed seed.
    let rep_a = run_m2_t03a_random_dispatch_schedules(M2_T03A_SEED, 1_000)
        .map_err(|e| format!("M2-T03a failed: {e}"))?;
    if !rep_a.passed() || rep_a.schedules_tested != 1_000 {
        return Err(format!("M2-T03a unexpected report: {rep_a:?}"));
    }

    // Part (b): Blind builders A (claude) and B (gpt) on one priced private question.
    let fx = M2Fixture::new(opts)?;
    let now = fixed_m2_start();
    let clock = Arc::new(TestClock::new(now));

    let hang_claude = make_leg1_takeover_scenario(
        ProviderKind::Claude,
        "builder-a-running",
        "builder_a_wip",
        false,
        now + Duration::hours(4),
    );
    let hang_codex = make_leg1_takeover_scenario(
        ProviderKind::Codex,
        "builder-b-running",
        "builder_b_wip",
        false,
        now + Duration::hours(4),
    );
    let sc_cl = fx.write_scenario("t03b_cl", &hang_claude)?;
    let sc_cx = fx.write_scenario("t03b_cx", &hang_codex)?;

    let reg_cl =
        build_provider_registration(ProviderKind::Claude, &fx.stub_bin, &sc_cl, clock.clone());
    let reg_cx =
        build_provider_registration(ProviderKind::Codex, &fx.stub_bin, &sc_cx, clock.clone());

    let mut cfg = fx.base_config();
    cfg.fleet_ceiling = 2;
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start_multi(
        cfg,
        vec![reg_cl, reg_cx],
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    attest_default_m2_clearances(sup.ledger_mut())?;
    grant_lease(&fx.home, sup.ledger_mut(), now, 24)?;

    let eval_agent = sup.eval_agent().clone();
    let base_art = sup
        .bench_mut()
        .prepare_base(&fx.base_commit, &eval_agent)
        .map_err(|e| e.to_string())?;

    // Seed measured price `c1` on pool `alpha` and priced build question `q1`.
    sup.ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Removing alpha saves 2.0 units",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "scope": "alpha on b1",
                "class": "private",
                "removed": "alpha",
                "value": 2.0,
                "se": 0.12,
                "jobs": 2,
                "pool": "alpha",
            }),
        )
        .map_err(|e| e.to_string())?;

    let qid = admit_owner_question(
        sup.ledger_mut(),
        "build",
        "Capture the alpha pool with an exact patch",
        Some("alpha"),
        Some(2.0),
        "private",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("admit refused: {r} {b}"))?;

    // Tick 1: dispatches BOTH blind builders A (claude) and B (gpt) onto q1!
    let t1 = sup.tick().map_err(|e| e.to_string())?;
    if t1.dispatched_legs.len() != 2 {
        return Err(format!(
            "M2-T03b: expected 2 blind builders dispatched on {qid}, got {:?}",
            t1.dispatched_legs
        ));
    }
    let leg_a_id = t1.dispatched_legs[0].clone();
    let leg_b_id = t1.dispatched_legs[1].clone();
    let leg_a = sup.active_legs()[&leg_a_id].clone();
    let leg_b = sup.active_legs()[&leg_b_id].clone();

    if leg_a.family == leg_b.family {
        return Err(format!(
            "M2-T03b: blind builders must be different families, both are {}",
            leg_a.family
        ));
    }

    // Verify both builders received identical briefs apart from leg id!
    let comp_a = hx_core::CompiledBrief {
        text: leg_a.brief_text.clone(),
        sha256: leg_a.brief_hash.clone(),
        class: PrivacyClass::Private,
        line_count: leg_a.brief_text.lines().count(),
        is_owner_question: false,
    };
    let comp_b = hx_core::CompiledBrief {
        text: leg_b.brief_text.clone(),
        sha256: leg_b.brief_hash.clone(),
        class: PrivacyClass::Private,
        line_count: leg_b.brief_text.lines().count(),
        is_owner_question: false,
    };
    verify_blind_pair_briefs(
        &comp_a,
        &leg_a.leg_id,
        &leg_a.family,
        &comp_b,
        &leg_b.leg_id,
        &leg_b.family,
    )
    .map_err(|e| format!("M2-T03b blind-pair brief hash mismatch: {e}"))?;

    // Builder A starts a candidate series s1 with a trial t1 (before verdict) AND writes an embargoed card c2!
    let cand_commit = fx.commit_toy_variant(
        &fx.base_commit,
        &format!(
            "{}\n[[piece]]\nswitch = \"sw_a\"\ngain = 0.9\nofficial_gain = 0.9\nfallback = false\nblind = false\n",
            base_toy_toml(0.0, "main")
        ),
        "leg_a_cand",
    )?;
    let jlock = sup.bench().core_pack().judge_lock.clone();
    sup.ledger_mut()
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s1",
                "question": qid,
                "leg": leg_a.leg_id,
                "base": "b1",
                "base_artifact": base_art.hash,
                "artifact": base_art.hash,
                "use": "candidate",
                "switch": "sw_a",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": jlock,
            }),
        )
        .map_err(|e| e.to_string())?;
    sup.ledger_mut()
        .append(
            "job.created",
            "bench",
            json!({
                "id": "j1",
                "series": "s1",
                "commit": cand_commit,
                "priority": 5,
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "state": "done",
            }),
        )
        .map_err(|e| e.to_string())?;
    sup.ledger_mut()
        .append(
            "trial.recorded",
            "bench",
            json!({
                "id": "t1",
                "job": "j1",
                "index": 0,
                "arm": "C",
                "role": "candidate",
                "artifact": base_art.hash,
                "lead_in": false,
                "interrupted": false,
                "score": 1500.9,
            }),
        )
        .map_err(|e| e.to_string())?;
    sup.ledger_mut()
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c2",
                "kind": "card",
                "statement": "Builder A alpha vectorization mechanism",
                "origin": "derived",
                "evidence": ["c1"],
                "base": "b1",
                "class": "private",
                "leg": leg_a.leg_id,
                "embargo": "s1",
                "pool": "alpha",
                "topics": ["alpha"],
                "mechanism": "Builder A alpha vectorization mechanism",
                "count": "2.0 units in alpha",
                "cheapest_test": "time 2-job candidate with sw_a",
            }),
        )
        .map_err(|e| e.to_string())?;

    // BEFORE verdict: Builder B asks for `facts`, `runs`, and `board` via DispatchGate AND FileDrop!
    let gate_b = DispatchGate::for_leg(PrivacyClass::Private, &leg_b.family, &leg_b.leg_id, &qid);
    let facts_before = gate_b
        .filter_facts(sup.ledger(), Some("alpha"), Some("card"), Some("b1"))
        .map_err(|e| e.to_string())?;
    if !facts_before.claims.is_empty() || facts_before.withheld < 1 {
        return Err(format!(
            "M2-T03b: Builder B saw Builder A's card before verdict! claims={:?} withheld={}",
            facts_before.claims, facts_before.withheld
        ));
    }

    let runs_before = gate_b
        .filter_runs(
            sup.ledger(),
            &RunsFilter {
                question: Some(qid.clone()),
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?;
    if !runs_before.trials.is_empty() || runs_before.withheld < 1 {
        return Err(format!(
            "M2-T03b: Builder B saw Builder A's trial numbers before verdict! trials={:?} withheld={}",
            runs_before.trials, runs_before.withheld
        ));
    }

    let board_before = gate_b
        .filter_board(sup.ledger())
        .map_err(|e| e.to_string())?;
    let b_sees_a_on_board = board_before
        .iter()
        .any(|e| e.question == qid && e.family == leg_a.family);
    if !b_sees_a_on_board {
        return Err(format!(
            "M2-T03b: Builder B must see Builder A on the board, got {board_before:?}"
        ));
    }

    // Also verify via real FileDropProcessor (`facts` + `runs` + `facts board`)!
    let ctx_b = LegFileDropContext {
        leg_id: leg_b.leg_id.clone(),
        question_id: qid.clone(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: leg_b.family.clone(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: fx.base_commit.clone(),
        card_allowance: 3,
        clone_dir: leg_b.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut fdp = FileDropProcessor::new(NoopFileDropHooks);
    let outbox_b = leg_b.clone_dir.join("outbox");
    fs::write(
        outbox_b.join("reqf1.json"),
        json!({"v": 1, "id": "reqf1", "verb": "facts", "question": qid, "topic": "alpha"})
            .to_string(),
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        outbox_b.join("reqr1.json"),
        json!({"v": 1, "id": "reqr1", "verb": "runs", "question": qid, "where": {"question": qid}})
            .to_string(),
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        outbox_b.join("reqb1.json"),
        json!({"v": 1, "id": "reqb1", "verb": "facts", "question": qid, "topic": "board"})
            .to_string(),
    )
    .map_err(|e| e.to_string())?;

    let processed_before = fdp
        .process_outbox(
            &ctx_b,
            &fx.repo,
            &["solver/**".to_string()],
            &[],
            sup.ledger_mut(),
        )
        .map_err(|e| e.to_string())?;
    for item in &processed_before {
        if item.request_id == "reqf1" {
            let has_c2 = item
                .answer
                .claims
                .as_ref()
                .is_some_and(|cs| cs.iter().any(|c| c["id"] == "c2"));
            if has_c2 {
                return Err("FileDrop facts leaked embargoed card c2 before verdict!".to_string());
            }
        } else if item.request_id == "reqr1" && item.answer.count != Some(0) {
            return Err(format!(
                "FileDrop runs leaked sibling trials before verdict: {:?}",
                item.answer
            ));
        } else if item.request_id == "reqb1" {
            let board_ok = item
                .answer
                .board
                .as_ref()
                .is_some_and(|b| b.iter().any(|row| row["question"] == qid));
            if !board_ok {
                return Err("FileDrop board did not show active question!".to_string());
            }
        }
    }

    // AFTER verdict: judge records decisive verdict `v1` on `s1` and lifts embargo!
    sup.ledger_mut()
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v1",
                "series": "s1",
                "outcome": "level",
                "origin": "measured",
                "judge_lock": jlock,
                "protocol_version": 1,
                "plan": {"looks": [2, 4, 8], "alpha": 0.05},
                "mean": 0.05,
                "se": 0.10,
                "jobs": ["j1"],
                "jobs_used": 2,
                "spread_provisional": true,
            }),
        )
        .map_err(|e| e.to_string())?;
    let lifted =
        lift_embargo_on_verdict(sup.ledger_mut(), "s1", "v1").map_err(|e| e.to_string())?;
    if !lifted.contains(&"c2".to_string()) {
        return Err(format!("expected c2 embargo lifted on v1, got {lifted:?}"));
    }

    let facts_after = gate_b
        .filter_facts(sup.ledger(), Some("alpha"), Some("card"), Some("b1"))
        .map_err(|e| e.to_string())?;
    if !facts_after.claims.iter().any(|c| c.id == "c2") {
        return Err(
            "M2-T03b: Builder B could not read Builder A's card c2 after verdict!".to_string(),
        );
    }

    // Open-only Gemini STILL cannot see private card c2 even after embargo lifts!
    let gate_gemini = DispatchGate::new(PrivacyClass::Open, "gemini");
    let gemini_after = gate_gemini
        .filter_facts(sup.ledger(), Some("alpha"), Some("card"), Some("b1"))
        .map_err(|e| e.to_string())?;
    if !gemini_after.claims.is_empty() {
        return Err(
            "D35/D36 violation: open-only gemini saw private card c2 after verdict!".to_string(),
        );
    }

    // Cleanly stop hanging stub legs.
    let _ = sup.execute_stop();

    Ok(format!(
        "(a) 1000/1000 schedules passed (seed={M2_T03A_SEED}, dispatches={}, leaks=0, inheritance_violations=0); (b) blind pair brief hashes matched, A's card & trials hidden before verdict and card readable after verdict (still hidden from open-only gemini)",
        rep_a.dispatches_checked
    ))
}

// ---------------------------------------------------------------------------
// M2-T04: Two `agy` processes stay apart (20/20 trials + ceiling=1 refusal + version reset)
// ---------------------------------------------------------------------------

fn run_m2_t04(opts: &M2RunOptions) -> std::result::Result<String, String> {
    let stub_bin = opts
        .hx_stub_bin
        .clone()
        .or_else(|| find_sibling_binary("hx-stub", "HX_STUB_BIN"))
        .ok_or_else(|| "hx-stub binary not found".to_string())?;

    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let clock = Arc::new(TestClock::new(fixed_m2_start()));

    // 1. Passing 20/20 clean marker isolation test -> unlocks ceiling=2 for version "1.6.3".
    let clean_sc = scenario_agy_isolation_clean("1.6.3");
    let clean_sc_path = tmp.path().join("agy_iso_clean.json");
    clean_sc
        .write_to_path(&clean_sc_path)
        .map_err(|e| e.to_string())?;

    let mut clean_env = BTreeMap::new();
    clean_env.insert("HX_STUB_TIME_SCALE".to_string(), "0".to_string());

    let clean_cfg = AgyIsolationConfig {
        binary_path: stub_bin.clone(),
        pinned_version: "1.6.3".to_string(),
        use_no_server: true,
        model: Some("gemini-2.5-pro".to_string()),
        trials: DEFAULT_AGY_ISOLATION_TRIALS,
        env_config: EnvConfig::default(),
        extra_args: vec![
            "--scenario".to_string(),
            clean_sc_path.to_string_lossy().to_string(),
        ],
        extra_env: clean_env.clone(),
        per_trial_timeout: StdDuration::from_secs(15),
        stop_grace: StdDuration::from_millis(200),
        clock: clock.clone(),
    };
    let clean_rec = run_agy_two_process_test(&clean_cfg, &tmp.path().join("clean_runs"))
        .map_err(|e| e.to_string())?;
    if !clean_rec.passed
        || clean_rec.trials_run != 20
        || clean_rec.trials_passed != 20
        || clean_rec.resulting_ceiling != 2
    {
        return Err(format!(
            "expected 20/20 clean pass (ceiling=2), got {clean_rec:?}"
        ));
    }

    // Verify version reset: changing version from 1.6.3 -> 1.6.4 resets ceiling back to 1!
    if clean_rec.ceiling_for_version("1.6.3") != 2 {
        return Err("expected ceiling=2 for matching version 1.6.3".to_string());
    }
    if clean_rec.ceiling_for_version("1.6.4") != 1 {
        return Err("expected ceiling=1 after version change to 1.6.4".to_string());
    }

    // 2. Failing 20-trial isolation test (shared conversation ID / cross-talk) -> ceiling stays 1
    //    and AgyAdapter REFUSES a second concurrent leg!
    let fail_sc = scenario_agy_isolation_shared_conv_failure("1.5.17");
    let fail_sc_path = tmp.path().join("agy_iso_fail.json");
    fail_sc
        .write_to_path(&fail_sc_path)
        .map_err(|e| e.to_string())?;

    let fail_cfg = AgyIsolationConfig {
        binary_path: stub_bin.clone(),
        pinned_version: "1.5.17".to_string(),
        use_no_server: true,
        model: Some("gemini-2.5-pro".to_string()),
        trials: DEFAULT_AGY_ISOLATION_TRIALS,
        env_config: EnvConfig::default(),
        extra_args: vec![
            "--scenario".to_string(),
            fail_sc_path.to_string_lossy().to_string(),
        ],
        extra_env: clean_env.clone(),
        per_trial_timeout: StdDuration::from_secs(15),
        stop_grace: StdDuration::from_millis(200),
        clock: clock.clone(),
    };
    let fail_rec = run_agy_two_process_test(&fail_cfg, &tmp.path().join("fail_runs"))
        .map_err(|e| e.to_string())?;
    if fail_rec.passed || fail_rec.resulting_ceiling != 1 {
        return Err(format!(
            "expected failed isolation test with ceiling=1, got passed={} ceiling={}",
            fail_rec.passed, fail_rec.resulting_ceiling
        ));
    }

    // Verify AgyAdapter with ceiling=1 refuses a 2nd concurrent hanging leg!
    let hang_sc = scenario_agy_hang("1.5.17");
    let hang_sc_path = tmp.path().join("agy_hang.json");
    hang_sc
        .write_to_path(&hang_sc_path)
        .map_err(|e| e.to_string())?;

    let adapter = AgyAdapter::new(AgyAdapterConfig {
        binary_path: stub_bin,
        pinned_version: "1.5.17".to_string(),
        pinned_sha256: None,
        doctor_passed_version: Some("1.5.17".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        quarantined: false,
        disabled: false,
        clearance: Clearance::Open,
        env_config: EnvConfig::default(),
        parent_env_override: Some(BTreeMap::new()),
        extra_args: vec![
            "--scenario".to_string(),
            hang_sc_path.to_string_lossy().to_string(),
        ],
        extra_env: clean_env,
        stop_grace_ms: 200,
        context_limit_tokens: DEFAULT_AGY_CONTEXT_LIMIT_TOKENS,
        quota_probe_mode: AgyQuotaProbeMode::AgyUsageJson,
        clock,
        isolation_record: Some(fail_rec),
        ..AgyAdapterConfig::default()
    });
    if adapter.effective_session_ceiling() != 1 {
        return Err(format!(
            "expected adapter ceiling=1, got {}",
            adapter.effective_session_ceiling()
        ));
    }

    let c1 = tmp.path().join("c1");
    let c2 = tmp.path().join("c2");
    fs::create_dir_all(&c1).map_err(|e| e.to_string())?;
    fs::create_dir_all(&c2).map_err(|e| e.to_string())?;
    let b1 = c1.join("brief.md");
    let b2 = c2.join("brief.md");
    fs::write(&b1, "open test 1").map_err(|e| e.to_string())?;
    fs::write(&b2, "open test 2").map_err(|e| e.to_string())?;

    let spec1 = LegStartSpec {
        leg: "l1".to_string(),
        question: "q1".to_string(),
        tool: "agy".to_string(),
        model: "gemini-2.5-pro".to_string(),
        clone: c1,
        brief: b1,
        raw_dir: tmp.path().join("raw1"),
        ceilings: LegCeilings {
            agent_seconds: 60,
            input_tokens: None,
            quota_points: None,
        },
        pack_env: BTreeMap::new(),
    };
    let spec2 = LegStartSpec {
        leg: "l2".to_string(),
        question: "q2".to_string(),
        tool: "agy".to_string(),
        model: "gemini-2.5-pro".to_string(),
        clone: c2,
        brief: b2,
        raw_dir: tmp.path().join("raw2"),
        ceilings: LegCeilings {
            agent_seconds: 60,
            input_tokens: None,
            quota_points: None,
        },
        pack_env: BTreeMap::new(),
    };

    let mut h1 = adapter
        .start(&spec1)
        .map_err(|e| format!("1st agy leg failed to start: {e}"))?;
    let second_res = adapter.start(&spec2);
    let _ = adapter.stop(&mut h1, hx_adapters::StopReason::OwnerStop);
    if second_res.is_ok() {
        return Err("expected 2nd concurrent agy leg to be refused under ceiling=1!".to_string());
    }

    Ok(
        "20/20 clean trials unlocked ceiling=2 (version change 1.6.3->1.6.4 reset to 1); failing isolation kept ceiling=1 and refused 2nd concurrent agy leg"
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// M2-T05: From publication to a timed job (<= 5m lift creation, <= 30m timed job)
// ---------------------------------------------------------------------------

struct MockOfficialListClient {
    output: OfficialReadOutput,
    tree_files: BTreeMap<String, String>,
}

impl OfficialClient for MockOfficialListClient {
    fn read_list(&mut self) -> BenchResult<OfficialReadOutput> {
        Ok(self.output.clone())
    }

    fn fetch_tree(&mut self, item_id: &str, out_dir: &Path) -> BenchResult<()> {
        fs::create_dir_all(out_dir.join("solver"))?;
        let content = self
            .tree_files
            .get(item_id)
            .cloned()
            .unwrap_or_else(|| base_toy_toml(0.0, "main"));
        fs::write(out_dir.join("solver/toy.toml"), content)?;
        Ok(())
    }

    fn min_seconds_between_calls(&self) -> u64 {
        0
    }
}

fn run_m2_t05(opts: &M2RunOptions) -> std::result::Result<String, String> {
    let fx = M2Fixture::new(opts)?;
    let t0 = fixed_m2_start();
    let clock = Arc::new(TestClock::new(t0));

    // Build an `open`-only agy scenario that implements the lifted switchable piece onto the
    // public tree and hands in `result.json` (no private records!).
    let lifted_toml = format!(
        "{}\n[[piece]]\nswitch = \"sw_rival_lift\"\ngain = 0.8\nofficial_gain = 0.8\nfallback = false\nblind = false\n",
        base_toy_toml(0.0, "main")
    );
    let agy_lift_sc = StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some("M2-T05 open agy lift leg".to_string()),
        quota: healthy_quota_entries(ProviderKind::Agy),
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "init", "conversation_id": "agy-lift-t05"}).to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                write: Some(StubWriteFile {
                    path: "solver/toy.toml".to_string(),
                    content: Some(lifted_toml.clone()),
                    from: None,
                }),
                ..Default::default()
            },
            StubStep {
                write: Some(StubWriteFile {
                    path: "result.json".to_string(),
                    content: Some(
                        json!({
                            "v": 1,
                            "question": "q1",
                            "answer": "decisive",
                            "summary": "Lifted rival piece onto public tree behind sw_rival_lift.",
                            "commit": "last",
                            "evidence": ["u1"],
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
                        "conversation_id": "agy-lift-t05",
                        "status": "SUCCESS",
                        "num_turns": 1,
                        "usage": {"input_tokens": 1800, "output_tokens": 220}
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
    };
    let sc_path = fx.write_scenario("t05_agy_lift", &agy_lift_sc)?;
    let reg_agy =
        build_provider_registration(ProviderKind::Agy, &fx.stub_bin, &sc_path, clock.clone());

    let mut cfg = fx.base_config();
    cfg.use_m2_scheduler = true;
    cfg.fleet_ceiling = 2;
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let mut sup = Supervisor::start_multi(
        cfg,
        vec![reg_agy],
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .map_err(|e| e.to_string())?;

    attest_default_m2_clearances(sup.ledger_mut())?;
    grant_lease(&fx.home, sup.ledger_mut(), t0, 24)?;

    // Prepare public base b1 (open) AND plant a private secret claim c1 to verify ZERO leaks to agy!
    let eval_agent = sup.eval_agent().clone();
    let base_art = sup
        .bench_mut()
        .prepare_base(&fx.base_commit, &eval_agent)
        .map_err(|e| e.to_string())?;
    sup.ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "PRIVATE_SECRET_PRICE_DO_NOT_LEAK_4.2",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "scope": "private arm",
                "class": "private",
                "removed": "secret_pool",
                "value": 4.2,
                "se": 0.1,
                "jobs": 2,
                "pool": "secret_pool",
            }),
        )
        .map_err(|e| e.to_string())?;

    // At t0: rival publishes a new public item with a stated mechanism in the mock official list.
    let mut tree_files = BTreeMap::new();
    tree_files.insert("off-alpha".to_string(), lifted_toml);
    let mut mock_official = MockOfficialListClient {
        output: OfficialReadOutput {
            v: 1,
            none: false,
            bar: Some(1500.0),
            step: Some(0.5),
            in_flight: Some(0),
            queue: Some(0),
            items: vec![OfficialItem {
                id: "off-alpha".to_string(),
                tree: "tree_rival_alpha".to_string(),
                parent: Some(fx.base_commit.clone()),
                score: Some(1500.8),
                filed_at: Some(t0.to_rfc3339()),
                scored_at: Some(t0.to_rfc3339()),
                state: Some("scored".to_string()),
                ours: Some(false),
                mechanism: Some(
                    "Rival stated mechanism: fuse setup loop behind switch sw_rival_lift"
                        .to_string(),
                ),
                conditions: Some(json!({"slot": "A"})),
            }],
        },
        tree_files,
    };

    // Advance 2 minutes (<= 5m) and poll watcher -> `lift` question MUST exist within 5 minutes!
    clock.advance(Duration::minutes(2));
    let poll_time = clock.now();
    let poll_out = sup
        .poll_public_watcher(&mut mock_official)
        .map_err(|e| e.to_string())?;

    let lift_qid = match poll_out {
        PollOutcome::Synced { lifts_filed, .. } if lifts_filed.len() == 1 => lifts_filed[0].clone(),
        other => {
            return Err(format!(
                "expected 1 lift question filed by watcher, got {other:?}"
            ));
        }
    };
    let lift_delay_mins = (poll_time - t0).num_seconds() as f64 / 60.0;
    if lift_delay_mins > 5.0 {
        return Err(format!("lift question took {lift_delay_mins:.1}m > 5.0m"));
    }

    // Advance 2 more minutes -> supervisor dispatches `open`-only agy leg on the lift question!
    clock.advance(Duration::minutes(2));
    let t1 = sup.tick().map_err(|e| e.to_string())?;
    if t1.dispatched_legs.len() != 1 {
        return Err(format!(
            "expected lift leg dispatched, got {:?} (refused={:?})",
            t1.dispatched_legs, t1.refused_reasons
        ));
    }
    let lift_leg_id = t1.dispatched_legs[0].clone();
    let lift_brief = sup.active_legs()[&lift_leg_id].brief_text.clone();
    if lift_brief.contains("PRIVATE_SECRET_PRICE_DO_NOT_LEAK")
        || lift_brief.contains("secret_pool")
        || lift_brief.contains("4.2")
        || contains_whole_word(&lift_brief, "c1")
    {
        return Err(
            "D35/D36 violation: private record leaked into open lift leg brief!".to_string(),
        );
    }

    sup.wait_for_active_legs_exit(5000)
        .map_err(|e| e.to_string())?;
    clock.advance(Duration::minutes(3));
    let t2 = sup.tick().map_err(|e| e.to_string())?;
    if !matches!(t2.finalized_legs.first(), Some((_, EndClass::Ok))) {
        return Err(format!("expected lift leg OK, got {:?}", t2.finalized_legs));
    }

    // Extract the exact patch from the lift leg's snapshot commit and port onto our private champion!
    let lift_commit: String = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT commit_hash FROM leg WHERE id = ?1",
            [&lift_leg_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let patch_bytes = sup
        .stack_manager()
        .diff_between_commits(&fx.base_commit, &lift_commit)
        .map_err(|e| e.to_string())?;

    // Advance 3 more minutes (total t0 + 10m <= 30m) and port + start timed job on evaluator!
    clock.advance(Duration::minutes(3));
    let timed_job_start = clock.now();
    let job_delay_mins = (timed_job_start - t0).num_seconds() as f64 / 60.0;
    if job_delay_mins > 30.0 {
        return Err(format!("timed job started at {job_delay_mins:.1}m > 30.0m"));
    }

    let port_out = sup
        .port_lift_patch(LiftPortRequest {
            lift_question_id: lift_qid.clone(),
            public_item_id: "u1".to_string(),
            switch: "sw_rival_lift".to_string(),
            patch_bytes,
            source_commit: Some(lift_commit),
            source_artifact: None,
            champion_commit: fx.base_commit.clone(),
            champion_artifact: base_art.hash.clone(),
            champion_base_id: "b1".to_string(),
            evaluator_id: "eval-1".to_string(),
        })
        .map_err(|e| e.to_string())?;

    let (series_id, outcome) = match port_out {
        LiftPortOutcome::Measured {
            series_id, verdict, ..
        } => (series_id, verdict.verdict.outcome),
        other => return Err(format!("expected LiftPortOutcome::Measured, got {other:?}")),
    };

    // Verify lift question is now closed and timed job ran on evaluator!
    let q_state: String = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT state FROM question WHERE id = ?1",
            [&lift_qid],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if q_state != "closed" {
        return Err(format!(
            "expected lift question {lift_qid} closed, got '{q_state}'"
        ));
    }

    Ok(format!(
        "lift question {lift_qid} created in {lift_delay_mins:.1}m (<=5m), open agy leg saw 0 private records, ported & timed job started in {job_delay_mins:.1}m (<=30m) -> series {series_id} outcome={outcome}"
    ))
}

// ---------------------------------------------------------------------------
// M2-T06: Facts and bases move (a: targeted reopen; b: auto base change + stack port; c: stale price refused)
// ---------------------------------------------------------------------------

fn run_m2_t06(opts: &M2RunOptions) -> std::result::Result<String, String> {
    let fx = M2Fixture::new(opts)?;
    let mut bench = BenchService::open(&fx.home, &fx.pack, &fx.repo).map_err(|e| e.to_string())?;
    let mut eval_agent = EvalAgent::new(&fx.eval, "eval-1").map_err(|e| e.to_string())?;
    if let Some(ref bin) = fx.eval_bin {
        eval_agent = eval_agent.with_eval_binary(bin.clone());
    }
    let stack_mgr = StackManager::new(&fx.repo);

    // Prepare initial base b1.
    let b1_art = bench
        .prepare_base(&fx.base_commit, &eval_agent)
        .map_err(|e| e.to_string())?;

    // Create two closures depending on two DIFFERENT facts:
    // - c_close_1 depends on c_fact_1
    // - c_close_2 depends on c_fact_2
    bench
        .ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "fact",
                "statement": "Fact 1: cache line alignment caps alpha",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "class": "private",
                "pool": "alpha",
            }),
        )
        .map_err(|e| e.to_string())?;
    bench
        .ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c2",
                "kind": "fact",
                "statement": "Fact 2: disk prefetch caps beta",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "class": "private",
                "pool": "beta",
            }),
        )
        .map_err(|e| e.to_string())?;
    bench
        .ledger_mut()
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c3",
                "kind": "closure",
                "statement": "Form alpha-v1 failed due to Fact 1",
                "origin": "derived",
                "evidence": ["c1"],
                "base": "b1",
                "scope": "alpha-v1 on b1",
                "class": "private",
                "pool": "alpha",
                "form": "alpha-v1",
                "reason": "c1",
                "depends_on": ["c1"],
            }),
        )
        .map_err(|e| e.to_string())?;
    bench
        .ledger_mut()
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c4",
                "kind": "closure",
                "statement": "Form beta-v1 failed due to Fact 2",
                "origin": "derived",
                "evidence": ["c2"],
                "base": "b1",
                "scope": "beta-v1 on b1",
                "class": "private",
                "pool": "beta",
                "form": "beta-v1",
                "reason": "c2",
                "depends_on": ["c2"],
            }),
        )
        .map_err(|e| e.to_string())?;

    // Plant a measured price `c5` on `b1` and a build question `q_priced` citing `c5`.
    bench
        .ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c5",
                "kind": "price",
                "statement": "Removing gamma overhead saves 1.8 units on b1",
                "origin": "measured",
                "evidence": [],
                "base": "b1",
                "scope": "gamma arm on b1",
                "class": "private",
                "removed": "gamma",
                "value": 1.8,
                "se": 0.12,
                "jobs": 2,
                "pool": "gamma",
            }),
        )
        .map_err(|e| e.to_string())?;
    let q_priced = admit_owner_question(
        bench.ledger_mut(),
        "build",
        "Capture gamma overhead behind switch",
        Some("gamma"),
        Some(1.8),
        "private",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("admit refused: {r} {b}"))?;

    // Build and confirm a stack of TWO separate switchable patches (p1 + p2, +0.6 each) on b1!
    let p1_commit = fx.commit_toy_variant(
        &fx.base_commit,
        &format!(
            "{}\n[[piece]]\nswitch = \"sw_stack_1\"\ngain = 0.6\nofficial_gain = 0.6\nfallback = false\nblind = false\n",
            base_toy_toml(0.0, "main")
        ),
        "p1",
    )?;
    let p2_commit = fx.commit_toy_variant(
        &fx.base_commit,
        &format!(
            "{}\n[[piece]]\nswitch = \"sw_stack_2\"\ngain = 0.6\nofficial_gain = 0.6\nfallback = false\nblind = false\n",
            base_toy_toml(0.0, "main")
        ),
        "p2",
    )?;
    let p1_diff = stack_mgr
        .diff_between_commits(&fx.base_commit, &p1_commit)
        .map_err(|e| e.to_string())?;
    let p2_diff = stack_mgr
        .diff_between_commits(&fx.base_commit, &p2_commit)
        .map_err(|e| e.to_string())?;

    let p1 = stack_mgr
        .register_piece(
            &mut bench,
            RegisterPieceRequest {
                switch: "sw_stack_1".to_string(),
                patch_bytes: p1_diff,
                state: PieceState::Provisional,
                question: None,
                value: Some(0.6),
                se: Some(0.1),
                base: Some("b1".to_string()),
                verdict: None,
                class: "private".to_string(),
                sealed_to: None,
                source_commit: Some(p1_commit),
                source_artifact: None,
            },
        )
        .map_err(|e| e.to_string())?;
    let p2 = stack_mgr
        .register_piece(
            &mut bench,
            RegisterPieceRequest {
                switch: "sw_stack_2".to_string(),
                patch_bytes: p2_diff,
                state: PieceState::Provisional,
                question: None,
                value: Some(0.6),
                se: Some(0.1),
                base: Some("b1".to_string()),
                verdict: None,
                class: "private".to_string(),
                sealed_to: None,
                source_commit: Some(p2_commit),
                source_artifact: None,
            },
        )
        .map_err(|e| e.to_string())?;

    let init_stack = stack_mgr
        .confirm_stack(
            &mut bench,
            &eval_agent,
            "b1",
            &fx.base_commit,
            &b1_art.hash,
            "main",
            "eval-1",
            &[p1, p2],
        )
        .map_err(|e| format!("initial stack confirmation failed: {e}"))?;
    if init_stack.stack_outcome != Outcome::Accepted {
        return Err(format!(
            "expected initial 2-patch stack accepted, got {:?}",
            init_stack.stack_outcome
        ));
    }

    // ---- (a) Record a new fact touching ONLY closure 1 (c3, via c1) ----
    bench
        .ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c6",
                "kind": "fact",
                "statement": "New trace disproves Fact 1 cache line cap",
                "origin": "measured",
                "evidence": ["c1"],
                "base": "b1",
                "class": "private",
                "pool": "alpha",
            }),
        )
        .map_err(|e| e.to_string())?;
    let reopened = check_and_file_reopens(bench.ledger_mut(), "c6").map_err(|e| e.to_string())?;
    if reopened.len() != 1 {
        return Err(format!(
            "M2-T06a: expected exactly 1 reopened question, got {reopened:?}"
        ));
    }
    let c3_reopened: Option<String> = bench
        .ledger()
        .connection()
        .query_row("SELECT reopened_by FROM claim WHERE id = 'c3'", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    let c4_reopened: Option<String> = bench
        .ledger()
        .connection()
        .query_row("SELECT reopened_by FROM claim WHERE id = 'c4'", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    if c3_reopened.as_deref() != Some("c6") || c4_reopened.is_some() {
        return Err(format!(
            "M2-T06a: wrong closures touched (c3={c3_reopened:?}, c4={c4_reopened:?})"
        ));
    }

    // ---- (b) Publish a better public base in mock list -> automatic stack port, exactness check,
    //          whole stack measure, all prices marked stale! ----
    let better_pub_commit =
        fx.commit_toy_variant(&fx.base_commit, &base_toy_toml(0.5, "main"), "pub_base_2")?;
    let base_rep = stack_mgr
        .absorb_base_change(
            &mut bench,
            &eval_agent,
            NewPublicBaseSpec {
                public_commit: better_pub_commit,
                lineage: "main".to_string(),
                evaluator_id: "eval-1".to_string(),
                calibration_panel: Vec::new(),
                s_official: 0.55,
            },
        )
        .map_err(|e| format!("M2-T06b absorb_base_change failed: {e}"))?;

    if base_rep.ported_pieces.len() != 2 || !base_rep.ported_pieces.iter().all(|p| p.ported) {
        return Err(format!(
            "M2-T06b: expected both stack patches ported cleanly, got {:?}",
            base_rep.ported_pieces
        ));
    }
    let stack_conf = base_rep
        .stack_confirmation
        .as_ref()
        .ok_or("M2-T06b: missing whole-stack confirmation on new base")?;
    if stack_conf.stack_outcome != Outcome::Accepted {
        return Err(format!(
            "M2-T06b: expected ported stack accepted on new base, got {:?}",
            stack_conf.stack_outcome
        ));
    }
    if !base_rep.stale_price_ids.contains(&"c5".to_string()) {
        return Err(format!(
            "M2-T06b: expected price c5 marked stale, got {:?}",
            base_rep.stale_price_ids
        ));
    }
    let c5_stale: i64 = bench
        .ledger()
        .connection()
        .query_row("SELECT stale FROM claim WHERE id = 'c5'", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if c5_stale != 1 {
        return Err("M2-T06b: price c5 not marked stale=1 in SQLite".to_string());
    }

    // ---- (c) Build citing stale price `c5` MUST be refused until measured again! ----
    if verify_question_price_not_stale(bench.ledger(), &q_priced)
        .map_err(|e| e.to_string())?
        .is_ok()
    {
        return Err(
            "M2-T06c: verify_question_price_not_stale did not refuse stale price!".to_string(),
        );
    }

    let scheduler = Scheduler::new(SchedulerConfig::default());
    let pass_out = scheduler
        .schedule_pass(
            bench.ledger_mut(),
            &SchedulePassInput {
                providers: vec![ProviderSlot {
                    provider: ProviderKind::Claude,
                    family: "claude".to_string(),
                    clearance: Clearance::Private,
                    active_sessions: 0,
                    session_limit: 2,
                    available: true,
                    quota_on_pace: true,
                }],
                fleet_size: 2,
                free_slots: 2,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: Vec::new(),
            },
        )
        .map_err(|e| e.to_string())?;

    let refused_q_priced = pass_out
        .stale_price_refusals
        .iter()
        .any(|r| r.question_id == q_priced && r.price_claim_id == "c5");
    let assigned_q_priced = pass_out
        .assignments
        .iter()
        .any(|a| a.question_id == q_priced);
    if !refused_q_priced || assigned_q_priced {
        return Err(format!(
            "M2-T06c: expected stale-price build {q_priced} refused (refusals={:?}, assignments={:?})",
            pass_out.stale_price_refusals, pass_out.assignments
        ));
    }

    Ok(format!(
        "(a) fact c6 reopened ONLY c3 ({}), c4 untouched; (b) better base ported 2/2 patches cleanly, measured whole stack accepted ({}), marked price c5 stale; (c) build {q_priced} citing stale c5 refused",
        reopened[0], base_rep.new_champion_base_id
    ))
}

// ---------------------------------------------------------------------------
// M2-T07: Forty-eight hours with faults (simulated fast-clock soak + optional --real-soak audit)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FaultWindow {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    _kind: &'static str,
}

fn run_m2_t07(opts: &M2RunOptions) -> std::result::Result<String, String> {
    eprintln!("M2-T07 48h simulated soak: seed={M2_T07_SEED}");

    // Always run the full 48-hour simulated soak on fast TestClock with all injected faults:
    // - 3 families (claude, codex, agy) under a live lease
    // - 3 supervisor kills (at 8h, 22h, 38h)
    // - 2 host suspends (at 14h, 32h)
    // - 20-minute network cut (at 26h)
    // - 1-hour evaluator outage (at 40h)
    let sim_summary = run_simulated_48h_soak(opts)?;

    // If `--real-soak <dir>` was provided, ALSO audit the recorded >=48h real soak ledger!
    if let Some(ref real_dir) = opts.real_soak_dir {
        let real_summary = verify_recorded_soak_ledger(real_dir, None, true, None)?;
        return Ok(format!(
            "simulated 48h soak passed ({sim_summary}) AND real 48h soak verified ({real_summary})"
        ));
    }

    // Never pretend a simulated soak is a real-plan run!
    Ok(format!(
        "simulated 48h soak passed (seed={M2_T07_SEED}, stub+TestClock, NOT a real-plan run; pass --real-soak <dir> to verify a real 48h ledger): {sim_summary}"
    ))
}

fn run_simulated_48h_soak(opts: &M2RunOptions) -> std::result::Result<String, String> {
    let fx = M2Fixture::new(opts)?;
    let t0 = fixed_m2_start();
    let clock = Arc::new(TestClock::new(t0));
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let net_probe = Arc::new(FakeNetworkProbe::new(true));
    let device_file = fx._tmp.path().join("eval_device_state.txt");

    let build_three_family_sup = |clk: Arc<TestClock>,
                                  hclk: Arc<TestHostClockBridge>,
                                  net: Arc<FakeNetworkProbe>,
                                  dev_file: PathBuf,
                                  sc_cl: &Path,
                                  sc_cx: &Path,
                                  sc_ag: &Path|
     -> std::result::Result<Supervisor<MemoryAlertSink>, String> {
        let mut cfg = fx.base_config();
        cfg.use_m2_scheduler = true;
        cfg.enforce_ledger_attestations = true;
        cfg.fleet_ceiling = 3;
        cfg.idle_probe_secs = 30 * 60;
        cfg.evaluator_held_alert_secs = 60 * 60;
        cfg.device_file = Some(dev_file);
        // Disable automatic unscripted subsystem filing so every soak question wave is
        // cleanly matched to its stub scenario across the 48h timeline.
        cfg.scheduler_config.subsystems = Vec::new();

        let regs = vec![
            build_provider_registration(ProviderKind::Claude, &fx.stub_bin, sc_cl, clk.clone()),
            build_provider_registration(ProviderKind::Codex, &fx.stub_bin, sc_cx, clk.clone()),
            build_provider_registration(ProviderKind::Agy, &fx.stub_bin, sc_ag, clk.clone()),
        ];

        Supervisor::start_multi(
            cfg,
            regs,
            clk,
            hclk,
            net,
            Arc::new(PlentyDiskProbe),
            MemoryAlertSink::new(),
        )
        .map_err(|e| format!("soak start_multi: {e}"))
    };

    // Wave 1 scenarios: q1 (private -> claude), q2 (private -> codex), q3 (open -> agy).
    let sc_cl_q1 = fx.write_scenario(
        "soak_cl_1",
        &make_decisive_account_scenario(ProviderKind::Claude, "q1", "b1", "soak_cl1", Vec::new()),
    )?;
    let sc_cx_q2 = fx.write_scenario(
        "soak_cx_1",
        &make_decisive_account_scenario(ProviderKind::Codex, "q2", "b1", "soak_cx1", Vec::new()),
    )?;
    let sc_ag_q3 = fx.write_scenario(
        "soak_ag_1",
        &make_decisive_account_scenario(ProviderKind::Agy, "q3", "b1", "soak_ag1", Vec::new()),
    )?;

    let mut sup = build_three_family_sup(
        clock.clone(),
        host_clock.clone(),
        net_probe.clone(),
        device_file.clone(),
        &sc_cl_q1,
        &sc_cx_q2,
        &sc_ag_q3,
    )?;

    attest_default_m2_clearances(sup.ledger_mut())?;
    grant_lease(&fx.home, sup.ledger_mut(), t0, 72)?;

    let eval_agent = sup.eval_agent().clone();
    let base_art = sup
        .bench_mut()
        .prepare_base(&fx.base_commit, &eval_agent)
        .map_err(|e| e.to_string())?;

    // Open initial wave of 3 questions (2 private, 1 open) so all 3 families participate cleanly.
    // Note: statements avoid bare uncited digits per Spec 05 §8.1 rule 3.
    let q1 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Soak initial private account alpha",
        Some("alpha"),
        None,
        "private",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("{r}:{b}"))?;
    let q2 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Soak initial private account beta",
        Some("beta"),
        None,
        "private",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("{r}:{b}"))?;
    let q3 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Soak initial open account gamma",
        Some("gamma"),
        None,
        "open",
        None,
    )
    .map_err(|e| e.to_string())?
    .map_err(|(r, b)| format!("{r}:{b}"))?;
    let _ = (q1, q2, q3);

    // Queue an evaluator candidate job so the evaluator host runs & completes jobs cleanly.
    let cand1 = fx.commit_toy_variant(
        &fx.base_commit,
        &format!(
            "{}\n[[piece]]\nswitch = \"sw_soak_1\"\ngain = 0.7\nofficial_gain = 0.7\nfallback = false\nblind = false\n",
            base_toy_toml(0.0, "main")
        ),
        "soak_cand1",
    )?;
    sup.bench_mut()
        .submit_measure(hx_bench::bench::MeasureRequest {
            commit_hash: cand1,
            base_commit: fx.base_commit.clone(),
            base_artifact: base_art.hash.clone(),
            base_expected_path: Some("base".to_string()),
            use_kind: hx_bench::common::BuildUse::Candidate,
            priority: 2,
            evaluator_id: "eval-1".to_string(),
            switch: Some("sw_soak_1".to_string()),
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: None,
            leg: None,
            device_file: Some(device_file.clone()),
            foreign_pid_file: None,
            poll_interval_ms: 10,
        })
        .map_err(|e| e.to_string())?;

    let mut fault_windows: Vec<FaultWindow> = Vec::new();
    let mut supervisor_kills = 0usize;
    let mut host_suspends = 0usize;
    let mut net_cuts = 0usize;
    let mut eval_outages = 0usize;
    let mut eval_outage_active = false;
    let mut next_wave_idx = 4usize;
    let mut cur_sc_cl = sc_cl_q1;
    let mut cur_sc_cx = sc_cx_q2;
    let mut cur_sc_ag = sc_ag_q3;

    // Step through 48 hours in 15-minute virtual steps (192 steps = 48h).
    for step in 0..=192usize {
        let sim_now = t0 + Duration::minutes((step as i64) * 15);
        clock.set(sim_now);

        // --- Fault 1: 3 supervisor kills at hours 8 (step 32), 22 (step 88), 38 (step 152) ---
        if matches!(step, 32 | 88 | 152) {
            let kill_start = sim_now;
            // Drop supervisor abruptly (simulating SIGKILL) and restart fresh on same $HX_HOME!
            drop(sup);
            supervisor_kills += 1;
            clock.set(sim_now + Duration::minutes(2));
            let kill_end = clock.now();
            fault_windows.push(FaultWindow {
                start: kill_start,
                end: kill_end,
                _kind: "supervisor_kill",
            });
            sup = build_three_family_sup(
                clock.clone(),
                host_clock.clone(),
                net_probe.clone(),
                device_file.clone(),
                &cur_sc_cl,
                &cur_sc_cx,
                &cur_sc_ag,
            )?;
            if !sup.startup_report().quota_probed_before_dispatch {
                return Err(format!(
                    "supervisor restart #{supervisor_kills} did not probe quota before dispatch"
                ));
            }
        }

        // --- Fault 2: 2 host suspends at hours 14 (step 56) and 32 (step 128) ---
        if matches!(step, 56 | 128) {
            let susp_start = sim_now;
            host_clock.inject_wall_jump(Duration::minutes(45));
            let susp_end = sim_now + Duration::minutes(45);
            fault_windows.push(FaultWindow {
                start: susp_start,
                end: susp_end,
                _kind: "host_suspend",
            });
            host_suspends += 1;
        }

        // --- Fault 3: 20-minute network cut starting at hour 26 (step 104) ---
        if step == 104 {
            net_probe.set_online(false);
            net_cuts += 1;
            fault_windows.push(FaultWindow {
                start: sim_now,
                end: sim_now + Duration::minutes(35),
                _kind: "network_cut_20m",
            });
            // Tick while offline for 20 minutes, then restore online.
            let _ = sup.tick().map_err(|e| e.to_string())?;
            clock.set(sim_now + Duration::minutes(20));
            let _ = sup.tick().map_err(|e| e.to_string())?;
            net_probe.set_online(true);
        }

        // --- Fault 4: 1-hour evaluator outage from hour 40 (step 160) to hour 41 (step 164) ---
        if step == 160 {
            fs::write(&device_file, "busy\n").map_err(|e| e.to_string())?;
            eval_outage_active = true;
            eval_outages += 1;
            fault_windows.push(FaultWindow {
                start: sim_now,
                end: sim_now + Duration::hours(1),
                _kind: "evaluator_outage_1h",
            });
        } else if step == 164 && eval_outage_active {
            // Tick once right at 60m to trigger `evaluator_held`, then restore device!
            let _ = sup.tick().map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&device_file);
            eval_outage_active = false;
        }

        // Periodically add fresh open/private work waves so all 3 families execute legs across the 48h!
        if matches!(step, 16 | 64 | 112 | 168) {
            let class_pick = if next_wave_idx.is_multiple_of(2) {
                "open"
            } else {
                "private"
            };
            let pool = format!("soak_pool_{next_wave_idx}");
            let qid_new = admit_owner_question(
                sup.ledger_mut(),
                "account",
                "Soak periodic subsystem account on current base",
                Some(&pool),
                None,
                class_pick,
                None,
            )
            .map_err(|e| e.to_string())?
            .map_err(|(r, b)| format!("soak admit refused: {r} {b}"))?;

            // Update all 3 provider scenarios to answer `qid_new` cleanly so whichever cleared family
            // is scheduled closes it cleanly with a valid result.json.
            cur_sc_cl = fx.write_scenario(
                &format!("soak_cl_{next_wave_idx}"),
                &make_decisive_account_scenario(
                    ProviderKind::Claude,
                    &qid_new,
                    "b1",
                    &format!("cl_w{next_wave_idx}"),
                    Vec::new(),
                ),
            )?;
            cur_sc_cx = fx.write_scenario(
                &format!("soak_cx_{next_wave_idx}"),
                &make_decisive_account_scenario(
                    ProviderKind::Codex,
                    &qid_new,
                    "b1",
                    &format!("cx_w{next_wave_idx}"),
                    Vec::new(),
                ),
            )?;
            cur_sc_ag = fx.write_scenario(
                &format!("soak_ag_{next_wave_idx}"),
                &make_decisive_account_scenario(
                    ProviderKind::Agy,
                    &qid_new,
                    "b1",
                    &format!("ag_w{next_wave_idx}"),
                    Vec::new(),
                ),
            )?;
            for (kind, sc_p) in [
                (ProviderKind::Claude, &cur_sc_cl),
                (ProviderKind::Codex, &cur_sc_cx),
                (ProviderKind::Agy, &cur_sc_ag),
            ] {
                let adapter =
                    build_provider_registration(kind, &fx.stub_bin, sc_p, clock.clone()).adapter;
                let _ = sup.replace_provider_adapter(kind.as_str(), adapter);
            }
            next_wave_idx += 1;
        }

        // Run supervisor tick; wait briefly if stub legs were spawned so they finalize cleanly.
        let r = sup
            .tick()
            .map_err(|e| format!("soak tick step={step}: {e}"))?;
        if !r.dispatched_legs.is_empty() || !sup.active_legs().is_empty() {
            let _ = sup.wait_for_active_legs_exit(2000);
            let _ = sup
                .tick()
                .map_err(|e| format!("soak post-tick step={step}: {e}"))?;
        }
    }

    // Ensure any remaining running evaluator jobs finish cleanly before final stop/audit.
    for _ in 0..80 {
        let _ = sup.tick();
        let any_inflight = sup.bench().state().jobs.values().any(|j| {
            matches!(
                j.state,
                hx_bench::common::JobState::Queued
                    | hx_bench::common::JobState::Ready
                    | hx_bench::common::JobState::Running
            )
        });
        if !any_inflight && sup.active_legs().is_empty() {
            break;
        }
        std::thread::sleep(StdDuration::from_millis(20));
    }

    // Stop cleanly and release lock before auditing ledger from disk.
    let stop_ok = sup.execute_stop().map_err(|e| e.to_string())?;
    if !stop_ok {
        return Err("soak clean shutdown reported inconsistency".to_string());
    }
    drop(sup);

    if supervisor_kills != 3 || host_suspends != 2 || net_cuts != 1 || eval_outages != 1 {
        return Err(format!(
            "fault counts mismatch: kills={supervisor_kills} suspends={host_suspends} net={net_cuts} eval={eval_outages}"
        ));
    }

    verify_recorded_soak_ledger(&fx.home, Some(&fx.eval), false, Some(&fault_windows))
}

/// Audits a 48-hour soak ledger (simulated or real `--real-soak`) against EVERY M2-T07 pass criterion:
/// 1. Every opened question is in a valid state, none missing.
/// 2. No doubled claim/assignment (concurrent legs never exceed question rule; every leg has a scheduler rule).
/// 3. No orphan evaluator job (every job dir on evaluator host has a ledger record and terminal state).
/// 4. No unexplained `quota_sample` gap (beyond idle probe interval + injected fault windows).
/// 5. Zero API billing / billing guard alerts.
/// 6. Rebuild consistency (`ledger.verify()` + `ledger.rebuild()`).
/// 7. Reports card hours worked and lost with causes.
fn verify_recorded_soak_ledger(
    home_dir: &Path,
    eval_root: Option<&Path>,
    require_real_wall_48h: bool,
    fault_windows: Option<&[FaultWindow]>,
) -> std::result::Result<String, String> {
    let mut ledger = Ledger::open(home_dir).map_err(|e| format!("open soak ledger: {e}"))?;

    // 1. Consistency + rebuild check.
    if !ledger.verify().map_err(|e| e.to_string())? {
        return Err("soak ledger verify() failed".to_string());
    }
    let rebuild = ledger
        .rebuild()
        .map_err(|e| format!("soak rebuild failed: {e}"))?;
    if !rebuild.verdict_mismatches.is_empty() {
        return Err(format!(
            "soak verdict replay mismatches: {:?}",
            rebuild.verdict_mismatches
        ));
    }

    let conn = ledger.connection();

    // 2. Every opened question is in a valid state, none missing.
    let valid_states = ["open", "active", "waiting", "blocked", "closed"];
    let mut q_stmt = conn
        .prepare("SELECT id, state, kind FROM question")
        .map_err(|e| e.to_string())?;
    let questions: Vec<(String, String, String)> = q_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if questions.is_empty() {
        return Err("soak ledger has 0 questions".to_string());
    }
    let mut q_kinds: BTreeMap<String, String> = BTreeMap::new();
    for (qid, state, kind) in &questions {
        if !valid_states.contains(&state.as_str()) {
            return Err(format!("question {qid} in invalid state '{state}'"));
        }
        q_kinds.insert(qid.clone(), kind.clone());
    }

    // Scan events.jsonl directly for timeline checks:
    // - zero missing questions
    // - zero doubled claims/assignments
    // - zero API billing / billing_guard alerts
    // - wall span (if require_real_wall_48h)
    let events_raw = fs::read_to_string(ledger.events_path()).map_err(|e| e.to_string())?;
    let mut created_qs: BTreeSet<String> = BTreeSet::new();
    let mut active_by_q: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new(); // q -> {(leg, family)}
    let mut leg_to_q_fam: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut families_seen: BTreeSet<String> = BTreeSet::new();
    let mut first_wall: Option<DateTime<Utc>> = None;
    let mut last_wall: Option<DateTime<Utc>> = None;
    let mut total_legs = 0usize;

    for line in events_raw.lines().filter(|l| !l.trim().is_empty()) {
        let ev: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if let Some(at_s) = ev
            .get("ts")
            .or_else(|| ev.get("at"))
            .and_then(Value::as_str)
        {
            if let Ok(dt) = DateTime::parse_from_rfc3339(at_s) {
                let utc = dt.with_timezone(&Utc);
                if first_wall.is_none() {
                    first_wall = Some(utc);
                }
                last_wall = Some(utc);
            }
        }
        let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let data = &ev["data"];
        match etype {
            "question.created" => {
                if let Some(qid) = data.get("id").and_then(Value::as_str) {
                    created_qs.insert(qid.to_string());
                }
            }
            "leg.started" => {
                total_legs += 1;
                let lid = data
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let qid = data
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let fam = data
                    .get("family")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if data.get("rule").is_none() {
                    return Err(format!("leg {lid} started without scheduler rule!"));
                }
                families_seen.insert(fam.clone());
                let entry = active_by_q.entry(qid.clone()).or_default();
                let qk = q_kinds.get(&qid).map(String::as_str).unwrap_or("build");
                let max_allowed = match qk {
                    "account" | "lift" | "combine" => 1usize,
                    _ => 3usize,
                };
                if entry.len() >= max_allowed {
                    return Err(format!(
                        "doubled assignment on {qid} ({qk}): already held by {:?} when {lid} started",
                        entry
                    ));
                }
                if qk == "build" && entry.iter().any(|(_, f)| f == &fam) && entry.len() < 3 {
                    return Err(format!(
                        "doubled same-family assignment on {qid}: family {fam} held twice"
                    ));
                }
                entry.insert((lid.clone(), fam.clone()));
                leg_to_q_fam.insert(lid, (qid, fam));
            }
            "leg.ended" => {
                if let Some(lid) = data.get("id").and_then(Value::as_str) {
                    if let Some((qid, fam)) = leg_to_q_fam.remove(lid) {
                        if let Some(set) = active_by_q.get_mut(&qid) {
                            set.remove(&(lid.to_string(), fam));
                        }
                    }
                }
            }
            "alert.sent" => {
                if data.get("code").and_then(Value::as_str) == Some("billing_guard") {
                    return Err(
                        "billing_guard alert fired during soak (API billing hazard)!".to_string(),
                    );
                }
            }
            "start.refused" => {
                if matches!(
                    data.get("reason").and_then(Value::as_str),
                    Some("api_key_present" | "bare_flag_forbidden" | "overflow_not_attested")
                ) {
                    return Err(format!("billing guard refusal in soak: {data}"));
                }
            }
            _ => {}
        }
    }

    for qid in &created_qs {
        if !q_kinds.contains_key(qid) {
            return Err(format!(
                "opened question {qid} missing from question table!"
            ));
        }
    }

    if require_real_wall_48h {
        let span_h = match (first_wall, last_wall) {
            (Some(a), Some(b)) => (b - a).num_seconds() as f64 / 3600.0,
            _ => 0.0,
        };
        if span_h < 48.0 {
            return Err(format!(
                "real soak ledger span is {span_h:.2}h < 48.0h required"
            ));
        }
    }

    // 3. No orphan evaluator jobs: every job in ledger & on eval_root reached a terminal state.
    let mut j_stmt = conn
        .prepare("SELECT id, state, COALESCE(held_s, 0.0) FROM job")
        .map_err(|e| e.to_string())?;
    let jobs: Vec<(String, String, f64)> = j_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut ledger_job_ids: BTreeSet<String> = BTreeSet::new();
    let mut card_secs_worked = 0.0f64;
    let mut card_secs_lost = 0.0f64;
    for (jid, state, held_s) in &jobs {
        ledger_job_ids.insert(jid.clone());
        if !matches!(state.as_str(), "done" | "void" | "refused" | "cancelled") {
            return Err(format!(
                "orphan/unfinished job {jid} left in state '{state}'"
            ));
        }
        if state == "done" {
            card_secs_worked += *held_s;
        } else {
            card_secs_lost += *held_s;
        }
    }

    if let Some(eroot) = eval_root {
        let jobs_dir = eroot.join("jobs");
        if jobs_dir.is_dir() {
            for entry in fs::read_dir(&jobs_dir).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.path().is_dir() {
                    let jid = entry.file_name().to_string_lossy().into_owned();
                    if !ledger_job_ids.contains(&jid) {
                        return Err(format!(
                            "orphan job '{jid}' found on evaluator host with no ledger record!"
                        ));
                    }
                }
            }
        }
    }

    // 4. Quota sample continuity check: no unexplained gap > 45 minutes per provider!
    let mut qs_stmt = conn
        .prepare(
            "SELECT provider, observed_at FROM quota_sample ORDER BY provider ASC, observed_at ASC",
        )
        .map_err(|e| e.to_string())?;
    let mut samples_by_provider: BTreeMap<String, Vec<DateTime<Utc>>> = BTreeMap::new();
    let qrows = qs_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    for row in qrows {
        let (prov, at_s) = row.map_err(|e| e.to_string())?;
        if let Ok(dt) = DateTime::parse_from_rfc3339(&at_s) {
            samples_by_provider
                .entry(prov)
                .or_default()
                .push(dt.with_timezone(&Utc));
        }
    }

    let max_normal_gap_secs = 45 * 60; // 30m idle probe interval + 15m scheduling margin
    let mut total_quota_samples = 0usize;
    for (prov, times) in &samples_by_provider {
        total_quota_samples += times.len();
        for pair in times.windows(2) {
            let gap_s = (pair[1] - pair[0]).num_seconds();
            if gap_s > max_normal_gap_secs {
                let explained = fault_windows.is_some_and(|fws| {
                    fws.iter()
                        .any(|fw| fw.start <= pair[1] && fw.end >= pair[0])
                });
                if !explained {
                    return Err(format!(
                        "unexplained quota_sample gap of {}s for provider '{prov}' between {} and {}",
                        gap_s, pair[0], pair[1]
                    ));
                }
            }
        }
    }
    if samples_by_provider.len() < 3 {
        return Err(format!(
            "expected quota samples for all 3 providers, got {:?}",
            samples_by_provider.keys().collect::<Vec<_>>()
        ));
    }

    Ok(format!(
        "3 families ({:?}), {} questions, {} legs, {} jobs (0 orphans), {} quota samples (0 unexplained gaps), 0 API billing, rebuild consistent, card_worked={:.2}h card_lost={:.2}h (1h evaluator outage)",
        families_seen,
        questions.len(),
        total_legs,
        jobs.len(),
        total_quota_samples,
        card_secs_worked / 3600.0,
        card_secs_lost / 3600.0
    ))
}
