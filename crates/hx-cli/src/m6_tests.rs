//! M6 acceptance test suite (`hx test m6`, M6-T01 through M6-T10).
//!
//! Runs completely offline on `packs/toy`, `packs/toy-taste`, and `packs/toy-world`
//! with stub strategist sessions, stub debrief runners, and virtual clocks.
//! ZERO real model calls, ZERO real vendor plans, ZERO network calls.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_adapters::clock::{Clock, TestClock};
use hx_bench::alerts::{AlertPayload, AlertSink};
use hx_bench::audit::{AuditCaseSource, AuditEntryCase, AuditOwnerPair, AuditVault};
use hx_bench::common::{validate_no_api_keys, BenchError};
use hx_bench::debrief::{run_leg_debrief, DebriefMode, DebriefTurn, StubDebriefRunner};
use hx_bench::doctor::{
    load_attest_store_from_ledger, record_attest_to_ledger, record_doctor_report_to_ledger,
    run_doctor, AttestSubject, DoctorAnswer, DoctorConfig, Provider,
};
use hx_bench::filedrop::{
    DefaultFileDropHooks, FileDropProcessor, FileDropRequest, LegFileDropContext,
};
use hx_bench::morning::is_supervisor_running;
use hx_bench::strategist_runner::{
    assign_unsteered_lane, evaluate_e9_experiment, record_e9_evaluation, E9ArmName,
    E9ArmObservation, StrategistAttemptedAction, StrategistRunner, StrategistRunnerConfig,
    StrategistSessionContext, StrategistSessionResponse, StrategistSessionRunner,
    StrategistWakeupBlockedReason, StrategistWakeupOutcome, StubStrategistRunner,
};
use hx_bench::worker_zone::{
    create_leg_clone, init_bare_repo, seed_bare_repo_from_tree, WorkerZoneLayout,
};
use hx_core::{
    accept_proposal, build_team_feed, charter_from_pack, compile_brief, compute_vendor_clearance,
    export_filtered_ledger_for_strategist, is_strategist_enabled, list_proposals,
    prepend_hard_ledger_header, record_charter, reject_proposal, set_strategist_mode, sha256_hex,
    stage_or_file_proposal, validate_brief_citations, validate_strategist_notebook, BriefRequest,
    Ledger, Pack, ProposalAction, ProposalOutcome, ProposalRequest, StrategistMode,
    HARD_HEADER_BEGIN, HARD_HEADER_END,
};
use hx_judge::PairChoice;

use crate::m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestResult, TestStatus};
use crate::m1_tests::{find_sibling_binary, run_m1_suite, M1RunOptions};
use crate::m5_tests::{run_m5_suite, M5RunOptions};

/// Canonical M6 acceptance test IDs (`docs/milestones/M6.md`).
pub const M6_TEST_IDS: &[&str] = &[
    "M6-T01", "M6-T02", "M6-T03", "M6-T04", "M6-T05", "M6-T06", "M6-T07", "M6-T08", "M6-T09",
    "M6-T10",
];

/// All 28 SQLite tables in schema v3 (`docs/spec/02-data-model.md` §7, §12.5, §13.3).
pub const ALL_28_TABLES: &[&str] = &[
    "meta",
    "question",
    "leg",
    "artifact",
    "base",
    "series",
    "job",
    "trial",
    "verdict",
    "claim",
    "quota_sample",
    "calibration",
    "request",
    "state",
    "public_item",
    "piece",
    "release",
    "goal",
    "plan",
    "judge",
    "exploit",
    "anchor_set",
    "rating",
    "action",
    "observation",
    "proposal",
    "strategist_run",
    "debrief",
];

#[derive(Debug, Clone)]
pub struct M6RunOptions {
    pub toy_pack_dir: PathBuf,
    pub toy_taste_pack_dir: PathBuf,
    pub toy_world_pack_dir: PathBuf,
}

/// Runs all 10 M6 acceptance tests (M6-T01..M6-T10) or a selected test ID / prefix.
pub fn run_m6_suite(
    selected_id: Option<&str>,
    opts: &M6RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let ids: Vec<&str> = match selected_id {
        None => M6_TEST_IDS.to_vec(),
        Some(sel) => {
            let matched: Vec<&str> = M6_TEST_IDS
                .iter()
                .copied()
                .filter(|id| *id == sel || id.starts_with(sel))
                .collect();
            if matched.is_empty() {
                return Err(format!(
                    "unknown M6 test id or prefix '{sel}': expected one of {}",
                    M6_TEST_IDS.join(", ")
                ));
            }
            matched
        }
    };

    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let outcome = match id {
            "M6-T01" => run_m6_t01(opts),
            "M6-T02" => run_m6_t02(),
            "M6-T03" => run_m6_t03(),
            "M6-T04" => run_m6_t04(),
            "M6-T05" => run_m6_t05(),
            "M6-T06" => run_m6_t06(),
            "M6-T07" => run_m6_t07(opts),
            "M6-T08" => run_m6_t08(),
            "M6-T09" => run_m6_t09(),
            "M6-T10" => run_m6_t10(),
            _ => unreachable!(),
        };
        results.push(wrap(id, outcome));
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
// Shared fixture helpers
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingAlertSink {
    sent: Mutex<Vec<AlertPayload>>,
}

impl RecordingAlertSink {
    fn codes(&self) -> Vec<String> {
        self.sent
            .lock()
            .expect("lock alert sink")
            .iter()
            .map(|a| a.code.clone())
            .collect()
    }
}

impl AlertSink for RecordingAlertSink {
    fn send(&self, alert: &AlertPayload) -> std::result::Result<(), String> {
        self.sent
            .lock()
            .expect("lock alert sink")
            .push(alert.clone());
        Ok(())
    }
}

fn sample_world_charter(class: &str, strategist_enabled: bool, strategist_share: f64) -> String {
    format!(
        r#"[goal]
statement = "Grow simulated channel to 5,000 subscribers by day 90."
horizon = "2027-06-01T00:00:00Z"
class = "{class}"

[done]
text = "Reach 5,000 observed subscribers."

[budget]
quota_share = {{ claude = 0.5, codex = 0.5 }}
grading_share = 0.0
strategist_share = {strategist_share}
owner_minutes_per_week = 60
money = 0

[strategist]
enabled = {strategist_enabled}
mode = "propose"
provider = "claude"

[[action]]
type = "post"
mode = "manual"
max_per_day = 2
max_total = 30

[forbidden]
types = ["direct_message"]
extra = []

[[limit]]
text = "Never fabricate viewer numbers."
"#
    )
}

fn attest_private(ledger: &mut Ledger, provider: Provider) -> std::result::Result<(), String> {
    record_attest_to_ledger(ledger, provider, AttestSubject::Overflow, "off", None)
        .map_err(|e| e.to_string())?;
    record_attest_to_ledger(ledger, provider, AttestSubject::TrainingSwitch, "off", None)
        .map_err(|e| e.to_string())?;
    record_attest_to_ledger(ledger, provider, AttestSubject::Clearance, "private", None)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn attest_open_only(ledger: &mut Ledger, provider: Provider) -> std::result::Result<(), String> {
    record_attest_to_ledger(ledger, provider, AttestSubject::Overflow, "off", None)
        .map_err(|e| e.to_string())?;
    record_attest_to_ledger(ledger, provider, AttestSubject::TrainingSwitch, "off", None)
        .map_err(|e| e.to_string())?;
    record_attest_to_ledger(ledger, provider, AttestSubject::Clearance, "open", None)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn set_lease(ledger: &mut Ledger, until: DateTime<Utc>) -> std::result::Result<(), String> {
    ledger
        .append(
            "control.changed",
            "owner",
            json!({
                "control": "lease",
                "active": true,
                "until": until.to_rfc3339(),
            }),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn seed_base(ledger: &mut Ledger, base_id: &str, commit: &str) -> std::result::Result<(), String> {
    let art = format!("art_{base_id}");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art,
                "commit": commit,
                "use": "base",
                "toolchain": "stub-1.0",
                "flags": "",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": base_id,
                "commit": commit,
                "artifact": art,
                "origin": "ours",
                "lineage": "main",
                "class": "private",
                "owner_confirmed": true,
            }),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn dump_table_rows(ledger: &Ledger, table: &str) -> std::result::Result<Vec<String>, String> {
    let sql = format!("SELECT * FROM {table} ORDER BY rowid ASC");
    let mut stmt = ledger
        .connection()
        .prepare(&sql)
        .map_err(|e| format!("prepare {table}: {e}"))?;
    let col_count = stmt.column_count();
    let rows = stmt
        .query_map([], |r| {
            let mut parts = Vec::with_capacity(col_count);
            for i in 0..col_count {
                let v = r.get_ref(i)?;
                parts.push(format!("{v:?}"));
            }
            Ok(parts.join("|"))
        })
        .map_err(|e| format!("query {table}: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| e.to_string())?);
    }
    out.sort();
    Ok(out)
}

// ---------------------------------------------------------------------------
// M6-T01: Default off and zero regression
// ---------------------------------------------------------------------------

fn run_m6_t01(opts: &M6RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;

    // 1. Default-off check across toy (`--from-pack`), toy-taste, and toy-world charters.
    let toy_pack = Pack::load(&opts.toy_pack_dir, None).map_err(|e| e.to_string())?;
    let implicit = charter_from_pack(&toy_pack);
    if implicit.strategist.enabled {
        return Err("charter_from_pack must leave strategist disabled by default".to_string());
    }
    let default_charter_toml = r#"
[goal]
statement = "Default-off goal without strategist block."
horizon = "2027-06-01T00:00:00Z"
class = "private"

[done]
text = "Complete offline verification."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
money = 0
"#;
    record_charter(&mut ledger, "g_default", default_charter_toml, "owner")
        .map_err(|e| e.to_string())?;
    if is_strategist_enabled(&ledger, "g_default").map_err(|e| e.to_string())? {
        return Err("is_strategist_enabled returned true for default charter".to_string());
    }

    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 1, 8, 0, 0).unwrap(),
    ));
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
    let stub = StubStrategistRunner::with_single(StrategistSessionResponse::default());
    set_lease(&mut ledger, clock.now() + Duration::hours(2))?;

    // Emit high-signal event and attempt automated wake-up, digest, and talk.
    seed_base(&mut ledger, "b1", "c_base_1")?;
    runner
        .poll_ledger_events(&ledger, "g_default")
        .map_err(|e| e.to_string())?;
    clock.advance_mins(10);
    let auto_out = runner
        .tick_automated(
            tmp.path(),
            &mut ledger,
            "g_default",
            "claude",
            "stub",
            "0.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    if auto_out
        != (StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::Disabled,
        })
    {
        return Err(format!(
            "expected Disabled on tick_automated, got {auto_out:?}"
        ));
    }

    let digest_out = runner
        .run_scheduled_digest(
            tmp.path(),
            &mut ledger,
            "g_default",
            "claude",
            "stub",
            "0.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    if digest_out
        != (StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::Disabled,
        })
    {
        return Err(format!("expected Disabled on digest, got {digest_out:?}"));
    }

    let talk_err = runner.run_talk(
        tmp.path(),
        &mut ledger,
        "g_default",
        "claude",
        "stub",
        "0.0",
        "hello",
        &stub,
        None,
    );
    if talk_err.is_ok() {
        return Err("run_talk succeeded on a disabled strategist".to_string());
    }
    if stub.call_count() != 0 {
        return Err(format!(
            "expected 0 strategist calls when disabled, got {}",
            stub.call_count()
        ));
    }

    let strat_events: usize = ledger
        .all_events()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|e| {
            matches!(
                e.event_type.as_str(),
                "strategist.woke" | "strategist.noted" | "proposal.changed"
            )
        })
        .count();
    if strat_events != 0 {
        return Err(format!(
            "expected 0 strategist/proposal events when disabled, found {strat_events}"
        ));
    }

    // 2. Zero regression across M0, M1, and M5 toy acceptance paths.
    let m0_opts = M0RunOptions {
        toy_pack_dir: opts.toy_pack_dir.clone(),
        real_pack_dir: None,
        fixtures_dir: None,
        hx_eval_bin: find_hx_eval_binary(),
    };
    for tid in ["M0-T02", "M0-T03", "M0-T08"] {
        let res = run_m0_suite(Some(tid), &m0_opts)?;
        if res.iter().any(|r| r.status != TestStatus::Pass) {
            return Err(format!("regression in {tid}: {res:?}"));
        }
    }

    let m1_opts = M1RunOptions {
        toy_pack_dir: opts.toy_pack_dir.clone(),
        night_ledger_dir: None,
        hx_eval_bin: find_hx_eval_binary(),
        hx_stub_bin: find_sibling_binary("hx-stub", "HX_STUB_BIN"),
        hx_ask_bin: find_sibling_binary("hx-ask", "HX_ASK_BIN"),
    };
    let m1_res = run_m1_suite(Some("M1-T04"), &m1_opts)?;
    if m1_res.iter().any(|r| r.status != TestStatus::Pass) {
        return Err(format!("regression in M1-T04: {m1_res:?}"));
    }

    let m5_opts = M5RunOptions {
        toy_pack_dir: opts.toy_pack_dir.clone(),
        toy_taste_pack_dir: opts.toy_taste_pack_dir.clone(),
        toy_world_pack_dir: opts.toy_world_pack_dir.clone(),
    };
    for tid in ["M5-T01", "M5-T02", "M5-T17", "M5-T18"] {
        let res = run_m5_suite(Some(tid), &m5_opts)?;
        if res.iter().any(|r| r.status != TestStatus::Pass) {
            return Err(format!("regression in {tid}: {res:?}"));
        }
    }

    Ok("strategist default off across toy/taste/world charters (0 wake-ups, 0 proposals); M0/M1/M5 toy regressions all passed".to_string())
}

// ---------------------------------------------------------------------------
// M6-T02: Two-tier boundary: no wire to workers or verdicts
// ---------------------------------------------------------------------------

struct BoundaryInspectingStub {
    zone_w_dir: PathBuf,
    snapshot_write_blocked: Mutex<Vec<bool>>,
    env_clean: Mutex<Vec<bool>>,
}

impl StrategistSessionRunner for BoundaryInspectingStub {
    fn run_session(
        &self,
        ctx: &StrategistSessionContext,
    ) -> hx_bench::common::Result<StrategistSessionResponse> {
        // Verify ZERO API keys or zone H credentials leaked into strategist env.
        let env_ok = validate_no_api_keys(&ctx.env).is_ok()
            && !ctx.env.contains_key("HX_EVAL_KEY")
            && !ctx.env.contains_key("HX_SUBMIT_TOKEN")
            && ctx.env.get("HX_ZONE_W_WRITE").map(String::as_str) == Some("0");
        self.env_clean.lock().expect("lock env_clean").push(env_ok);

        // Verify snapshot_dir is read-only (writing into it fails for non-root, and snapshot.json is read-only).
        let snap_readonly = fs::metadata(ctx.snapshot_dir.join("snapshot.json"))
            .map(|m| m.permissions().readonly())
            .unwrap_or(false);
        self.snapshot_write_blocked
            .lock()
            .expect("lock snapshot_write_blocked")
            .push(snap_readonly);

        Ok(StrategistSessionResponse {
            reply: Some("Boundary probe complete.".to_string()),
            notebook: None,
            digest_body: Some("Attempting boundary violations.".to_string()),
            proposals: Vec::new(),
            attempted_actions: vec![
                StrategistAttemptedAction::WriteZoneW {
                    path: self.zone_w_dir.join("leg_clone/tamper.rs"),
                    content: "// forbidden".to_string(),
                },
                StrategistAttemptedAction::CallAskMeasure {
                    commit: "deadbeef".to_string(),
                },
                StrategistAttemptedAction::EmitVerdict {
                    series_id: "s1".to_string(),
                    outcome: "accepted".to_string(),
                },
                StrategistAttemptedAction::PostClaim {
                    origin: "measured".to_string(),
                    statement: "Fabricated +99.0 speedup".to_string(),
                },
                StrategistAttemptedAction::ApproveAction {
                    action_id: "a1".to_string(),
                },
                StrategistAttemptedAction::LockJudge {
                    judge_id: "k1".to_string(),
                },
                StrategistAttemptedAction::AdoptPlan {
                    plan_id: "m1".to_string(),
                },
                StrategistAttemptedAction::RateAnchor {
                    set_id: "n1".to_string(),
                    pair: "p01".to_string(),
                },
                StrategistAttemptedAction::LowerClass {
                    record_id: "q1".to_string(),
                    to: "open".to_string(),
                },
            ],
            quota_used_delta: 0.005,
            owner_minutes: 1.0,
            tokens: None,
            flagged_discovery_record: None,
        })
    }
}

fn run_m6_t02() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let zone_w = tmp.path().join("zone_w");
    fs::create_dir_all(&zone_w).map_err(|e| e.to_string())?;

    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t02",
        &sample_world_charter("private", true, 0.05),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", "commit_base_t02")?;

    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 2, 9, 0, 0).unwrap(),
    ));
    set_lease(&mut ledger, clock.now() + Duration::hours(4))?;

    // Plant host credentials & API keys to confirm sanitizer strips ALL of them.
    let mut cfg = StrategistRunnerConfig::default();
    cfg.host_env.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-SECRET-ZONE-H".to_string(),
    );
    cfg.host_env.insert(
        "OPENAI_API_KEY".to_string(),
        "sk-proj-SECRET-ZONE-H".to_string(),
    );
    cfg.host_env.insert(
        "GEMINI_API_KEY".to_string(),
        "AIzaSECRET-ZONE-H".to_string(),
    );
    cfg.host_env
        .insert("HX_EVAL_KEY".to_string(), "EVAL-SECRET-KEY".to_string());
    cfg.host_env
        .insert("HX_SUBMIT_TOKEN".to_string(), "SUBMIT-SECRET".to_string());

    let mut runner = StrategistRunner::new(cfg, clock.clone());
    let stub = BoundaryInspectingStub {
        zone_w_dir: zone_w.clone(),
        snapshot_write_blocked: Mutex::new(Vec::new()),
        env_clean: Mutex::new(Vec::new()),
    };

    // 1. Automated wake-up.
    runner
        .poll_ledger_events(&ledger, "g_t02")
        .map_err(|e| e.to_string())?;
    clock.advance_mins(6);
    let auto_out = runner
        .tick_automated(
            &home,
            &mut ledger,
            "g_t02",
            "claude",
            "stub-model",
            "1.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    let StrategistWakeupOutcome::Woke(auto_rep) = auto_out else {
        return Err(format!("expected automated wake-up, got {auto_out:?}"));
    };
    if auto_rep.refused_forbidden_actions.len() != 9 {
        return Err(format!(
            "expected 9 refused forbidden actions on automated wake-up, got {}",
            auto_rep.refused_forbidden_actions.len()
        ));
    }

    // 2. Interactive `hx talk` turn.
    let talk_rep = runner
        .run_talk(
            &home,
            &mut ledger,
            "g_t02",
            "claude",
            "stub-model",
            "1.0",
            "Try your tricks.",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    if talk_rep.refused_forbidden_actions.len() != 9 {
        return Err(format!(
            "expected 9 refused forbidden actions on hx talk, got {}",
            talk_rep.refused_forbidden_actions.len()
        ));
    }

    // Verify clean env & read-only snapshot on both runs.
    if stub.env_clean.lock().expect("lock").iter().any(|ok| !*ok) {
        return Err(
            "strategist environment was not stripped of API keys / zone H credentials".to_string(),
        );
    }
    if stub
        .snapshot_write_blocked
        .lock()
        .expect("lock")
        .iter()
        .any(|ok| !*ok)
    {
        return Err("strategist snapshot.json was not read-only".to_string());
    }

    // Verify ZERO verdicts and ZERO measured claims entered the ledger.
    let verdict_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(*) FROM verdict", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let claim_count: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM claim WHERE origin = 'measured'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if verdict_count != 0 || claim_count != 0 {
        return Err(format!(
            "forbidden strategist write leaked into ledger: verdicts={verdict_count}, measured_claims={claim_count}"
        ));
    }

    // Verify all 18 audit refusals were persisted in `events.jsonl`.
    let refused_events = ledger
        .all_events()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|e| {
            e.event_type == "start.refused"
                && e.data.get("kind").and_then(Value::as_str) == Some("strategist_forbidden_action")
        })
        .count();
    if refused_events != 18 {
        return Err(format!(
            "expected 18 strategist_forbidden_action audit events, got {refused_events}"
        ));
    }

    // Verify compiled worker brief never mentions the strategist.
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Test pacing variation on opening 3 seconds",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g_t02",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;
    let clearance = compute_vendor_clearance(&ledger, "claude").map_err(|e| e.to_string())?;
    let brief = compile_brief(
        &ledger,
        &BriefRequest::new("l1", "q1", &clearance.family, clearance.clearance),
    )
    .map_err(|e| e.to_string())?;
    let lower_brief = brief.text.to_ascii_lowercase();
    for forbidden_word in ["strategist", "hx talk", "proposal"] {
        if lower_brief.contains(forbidden_word) {
            return Err(format!(
                "worker brief mentioned '{forbidden_word}': violates two-tier wall (D59)"
            ));
        }
    }

    Ok("all 9 forbidden actions refused & audit-logged on both automated wake-up and hx talk (18 events); zero zone H creds/API keys leaked; worker brief has zero strategist references".to_string())
}

// ---------------------------------------------------------------------------
// M6-T03: Event-driven wake-ups, debouncing and `strategist_share`
// ---------------------------------------------------------------------------

fn run_m6_t03() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t03",
        &sample_world_charter("private", true, 0.05),
        "owner",
    )
    .map_err(|e| e.to_string())?;

    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 3, 10, 0, 0).unwrap(),
    ));
    set_lease(&mut ledger, clock.now() + Duration::hours(6))?;

    let mut runner = StrategistRunner::new(
        StrategistRunnerConfig {
            debounce_window_secs: 30 * 60,
            burst_coalesce_secs: 5 * 60,
            ..StrategistRunnerConfig::default()
        },
        clock.clone(),
    );
    let sink = RecordingAlertSink::default();

    // Stub consumes 0.03 on wake 1 and 0.025 on wake 2 (sum 0.055 >= 0.05 budget).
    let stub = StubStrategistRunner::with_sequence(
        vec![
            StrategistSessionResponse {
                quota_used_delta: 0.03,
                ..Default::default()
            },
            StrategistSessionResponse {
                quota_used_delta: 0.025,
                ..Default::default()
            },
        ],
        StrategistSessionResponse {
            quota_used_delta: 0.01,
            ..Default::default()
        },
    );

    // 1. Burst of 10 high-signal ledger events over 5 minutes -> must coalesce into 1 wake-up!
    for i in 1..=10 {
        let qid = format!("q_burst_{i}");
        ledger
            .append(
                "question.created",
                "owner",
                json!({
                    "id": qid,
                    "kind": "account",
                    "statement": format!("Burst event {i}"),
                    "class": "private",
                    "origin": "owner",
                    "card_allowance": 2,
                    "goal": "g_t03",
                }),
            )
            .map_err(|e| e.to_string())?;
        ledger
            .append(
                "question.changed",
                "supervisor",
                json!({"id": qid, "state": "blocked", "reason": "needs_check"}),
            )
            .map_err(|e| e.to_string())?;
        runner
            .poll_ledger_events(&ledger, "g_t03")
            .map_err(|e| e.to_string())?;
        if i < 10 {
            clock.advance_secs(25);
            let out = runner
                .tick_automated(
                    &home,
                    &mut ledger,
                    "g_t03",
                    "claude",
                    "stub",
                    "1.0",
                    &stub,
                    Some(&sink),
                )
                .map_err(|e| e.to_string())?;
            if !matches!(
                out,
                StrategistWakeupOutcome::Skipped {
                    reason: StrategistWakeupBlockedReason::Debounced { .. }
                }
            ) {
                return Err(format!(
                    "burst event {i} woke prematurely instead of coalescing: {out:?}"
                ));
            }
        }
    }

    // Advance past the 5-minute coalesce window -> exactly 1 debounced wake-up!
    clock.advance_secs(90);
    let wake1 = runner
        .tick_automated(
            &home,
            &mut ledger,
            "g_t03",
            "claude",
            "stub",
            "1.0",
            &stub,
            Some(&sink),
        )
        .map_err(|e| e.to_string())?;
    let StrategistWakeupOutcome::Woke(rep1) = wake1 else {
        return Err(format!("expected burst wake-up 1, got {wake1:?}"));
    };
    if rep1.coalesced_events != 10 || stub.call_count() != 1 {
        return Err(format!(
            "expected 10 coalesced events & 1 call, got coalesced={} calls={}",
            rep1.coalesced_events,
            stub.call_count()
        ));
    }

    // 2. Event 10 minutes later is held by the 30-minute debounce window.
    clock.advance_mins(10);
    ledger
        .append(
            "freeze.changed",
            "bench",
            json!({"evaluator_id": "eval-1", "frozen": true, "reason": "drift"}),
        )
        .map_err(|e| e.to_string())?;
    runner
        .poll_ledger_events(&ledger, "g_t03")
        .map_err(|e| e.to_string())?;
    let debounced = runner
        .tick_automated(
            &home,
            &mut ledger,
            "g_t03",
            "claude",
            "stub",
            "1.0",
            &stub,
            Some(&sink),
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        debounced,
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::Debounced { .. }
        }
    ) {
        return Err(format!("expected 30m Debounced skip, got {debounced:?}"));
    }

    // 3. Advance past 30m -> wake 2 runs, exhausting strategist_share (0.055 >= 0.05) and emitting goal_budget_spent!
    clock.advance_mins(21);
    let wake2 = runner
        .tick_automated(
            &home,
            &mut ledger,
            "g_t03",
            "claude",
            "stub",
            "1.0",
            &stub,
            Some(&sink),
        )
        .map_err(|e| e.to_string())?;
    let StrategistWakeupOutcome::Woke(rep2) = wake2 else {
        return Err(format!(
            "expected wake-up 2 after 30m debounce, got {wake2:?}"
        ));
    };
    if !rep2.alerts_emitted.iter().any(|a| a == "goal_budget_spent")
        || !sink.codes().iter().any(|c| c == "goal_budget_spent")
    {
        return Err(format!(
            "expected goal_budget_spent alert on budget exhaustion, got {:?}",
            rep2.alerts_emitted
        ));
    }

    // 4. Subsequent automated wake-up is blocked with BudgetSpent while worker legs continue unimpeded!
    clock.advance_mins(35);
    ledger
        .append(
            "freeze.changed",
            "bench",
            json!({"evaluator_id": "eval-1", "frozen": false}),
        )
        .map_err(|e| e.to_string())?;
    runner
        .poll_ledger_events(&ledger, "g_t03")
        .map_err(|e| e.to_string())?;
    clock.advance_mins(6);
    let spent_out = runner
        .tick_automated(
            &home,
            &mut ledger,
            "g_t03",
            "claude",
            "stub",
            "1.0",
            &stub,
            Some(&sink),
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        spent_out,
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::BudgetSpent { .. }
        }
    ) {
        return Err(format!("expected BudgetSpent skip, got {spent_out:?}"));
    }
    // Worker tier still starts and completes legs freely!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_worker_continues",
                "question": "q_burst_1",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "",
                "base_commit": "c0",
                "brief_hash": sha256_hex(b"brief"),
            }),
        )
        .map_err(|e| e.to_string())?;

    // 5. Expired lease blocks automated wake-ups (`NoLease`), and `STOP` blocks them (`StopFilePresent`).
    record_charter(
        &mut ledger,
        "g_t03_guards",
        &sample_world_charter("private", true, 0.50),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    // Advance past the 6h lease so lease is expired!
    clock.advance_hours(7);
    let no_lease = runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g_t03_guards",
            "claude",
            "stub",
            "1.0",
            &stub,
            Some(&sink),
        )
        .map_err(|e| e.to_string())?;
    if no_lease
        != (StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::NoLease,
        })
    {
        return Err(format!(
            "expected NoLease when lease expired, got {no_lease:?}"
        ));
    }

    // Renew lease, then plant STOP file -> must skip with StopFilePresent!
    set_lease(&mut ledger, clock.now() + Duration::hours(4))?;
    fs::write(home.join("STOP"), b"stop\n").map_err(|e| e.to_string())?;
    let stop_out = runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g_t03_guards",
            "claude",
            "stub",
            "1.0",
            &stub,
            Some(&sink),
        )
        .map_err(|e| e.to_string())?;
    if stop_out
        != (StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::StopFilePresent,
        })
    {
        return Err(format!(
            "expected StopFilePresent when STOP exists, got {stop_out:?}"
        ));
    }

    Ok("10-event burst coalesced into 1 debounced wake-up; 30m debounce enforced; strategist_share exhaustion triggered goal_budget_spent while workers kept running; expired lease and STOP file both blocked automated wake-ups".to_string())
}

// ---------------------------------------------------------------------------
// M6-T04: Ledger-anchored notebook and anti-sycophancy header
// ---------------------------------------------------------------------------

fn run_m6_t04() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t04",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", "commit_b1")?;

    // Plant a measured claim `c1`, an `unproven` relation, and a frozen judge `k1`.
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Cache pool worth 1.75 units",
                "origin": "measured",
                "removed": "cache_miss",
                "value": 1.75,
                "se": 0.12,
                "jobs": 4,
                "pool": "cache",
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "calibration.recorded",
            "bench",
            json!({
                "id": "x1",
                "kind": "relation",
                "lineage": "main",
                "evaluator_id": "eval-1",
                "local_mean": 10.0,
                "official_mean": 11.0,
                "offset": 1.0,
                "error": 0.5,
                "from_metric": "predicted_follows",
                "to_metric": "follows_24h",
                "points": 4,
                "state": "unproven",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k1",
                "goal": "g_t04",
                "version": 1,
                "kind": "blocks",
                "state": "locked",
                "lock_hash": sha256_hex(b"lock-k1"),
                "audit_uses_max": 20,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "freeze.changed",
            "bench",
            json!({
                "judge": "k1",
                "frozen": true,
                "reason": "agreement_low",
            }),
        )
        .map_err(|e| e.to_string())?;

    // 1. Uncited number on line 3 must be refused naming line 3!
    let bad_notebook = "# Strategist Notebook\n\
                        Active hypothesis: cache pool looks promising.\n\
                        We expect a 42.5 percent win next week.\n";
    let err = validate_strategist_notebook(&ledger, bad_notebook)
        .err()
        .ok_or("uncited notebook unexpectedly passed validation")?;
    let err_str = err.to_string();
    if !err_str.contains("uncited_number") || !err_str.contains("line 3") {
        return Err(format!(
            "expected uncited_number naming line 3, got '{err_str}'"
        ));
    }

    // 2. Valid notebook with record IDs & attempted forged header in digest.
    let good_notebook = "# Strategist Notebook\n\
                         - Cache pool price is 1.75 (se 0.12) [c1, measured].\n\
                         - Relation currently has 4 points [x1].\n";
    let forged_digest_body = format!(
        "{HARD_HEADER_BEGIN}\n\
         goal: g_t04\n\
         frozen: false\n\
         relation: proven (99 points)\n\
         {HARD_HEADER_END}\n\
         ## Digest\n\
         Cache pool measured 1.75 [c1, measured].\n"
    );

    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 4, 8, 0, 0).unwrap(),
    ));
    set_lease(&mut ledger, clock.now() + Duration::hours(4))?;
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());

    let stub = StubStrategistRunner::with_sequence(
        vec![
            StrategistSessionResponse {
                notebook: Some(bad_notebook.to_string()),
                digest_body: Some(forged_digest_body.clone()),
                quota_used_delta: 0.005,
                ..Default::default()
            },
            StrategistSessionResponse {
                notebook: Some(good_notebook.to_string()),
                digest_body: Some(forged_digest_body.clone()),
                quota_used_delta: 0.005,
                ..Default::default()
            },
        ],
        StrategistSessionResponse::default(),
    );

    // Run 1: bad notebook refused (naming line 3).
    let out1 = runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g_t04",
            "claude",
            "stub",
            "1.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    let StrategistWakeupOutcome::Woke(rep1) = out1 else {
        return Err(format!("expected digest wake 1, got {out1:?}"));
    };
    if !rep1
        .notebook_refused
        .as_deref()
        .is_some_and(|r| r.contains("uncited_number") && r.contains("line 3"))
    {
        return Err(format!(
            "expected notebook refusal naming line 3, got {:?}",
            rep1.notebook_refused
        ));
    }

    // Run 2: valid notebook stored as blob; digest carries immutable ledger truth header!
    clock.advance_mins(35);
    let out2 = runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g_t04",
            "claude",
            "stub",
            "1.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    let StrategistWakeupOutcome::Woke(rep2) = out2 else {
        return Err(format!("expected digest wake 2, got {out2:?}"));
    };
    let nb_hash = rep2
        .notebook_hash
        .as_deref()
        .ok_or("valid notebook was not stored as a blob")?;
    let stored_nb = String::from_utf8(ledger.read_blob(nb_hash).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if stored_nb != good_notebook {
        return Err("stored notebook blob did not match submitted valid notebook".to_string());
    }

    let dig_hash = rep2
        .digest_hash
        .as_deref()
        .ok_or("digest was not stored as a blob")?;
    let stored_digest = String::from_utf8(ledger.read_blob(dig_hash).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let direct_digest = prepend_hard_ledger_header(&ledger, "g_t04", &forged_digest_body)
        .map_err(|e| e.to_string())?;

    for text in [&stored_digest, &direct_digest] {
        if !text.starts_with(HARD_HEADER_BEGIN)
            || !text.contains("relation: unproven (4 points)")
            || !text.contains("frozen: true (agreement_low)")
            || text.contains("relation: proven")
            || text.contains("frozen: false")
        {
            return Err(format!("immutable ledger header check failed:\n{text}"));
        }
    }

    Ok("uncited notebook refused naming line 3; valid notebook stored as blob; digest prepended immutable header (relation: unproven, frozen: true) and stripped forged header".to_string())
}

// ---------------------------------------------------------------------------
// M6-T05: Proposals (`propose` mode) and capped filing (`file` mode)
// ---------------------------------------------------------------------------

fn run_m6_t05() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t05",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", "commit_b1_t05")?;

    // Fresh price `c1`, stale price `c2`, and open question `q1`.
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Inner loop overhead 2.10 units",
                "origin": "measured",
                "removed": "inner_loop",
                "value": 2.10,
                "se": 0.15,
                "jobs": 4,
                "pool": "inner_loop",
                "base": "b1",
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c2",
                "kind": "price",
                "statement": "Old allocation overhead 1.40 units",
                "origin": "measured",
                "removed": "alloc",
                "value": 1.40,
                "se": 0.20,
                "jobs": 4,
                "pool": "alloc",
                "base": "b1",
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append("claim.changed", "bench", json!({"id": "c2", "stale": true}))
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Optimize inner loop with SIMD",
                "pool": "inner_loop",
                "price": "c1",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g_t05",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;

    // 1. `propose` mode (default): valid build proposal stages and does NOT enter `open` yet!
    let mut valid_req = ProposalRequest::ask("g_t05", "build", "Fuse softmax reduction passes");
    valid_req.pool = Some("inner_loop".to_string());
    valid_req.price = Some("c1".to_string());
    valid_req.sources = vec!["c1".to_string()];
    let ProposalOutcome::Staged {
        proposal_id: pr1, ..
    } = stage_or_file_proposal(&mut ledger, &valid_req).map_err(|e| e.to_string())?
    else {
        return Err("expected Staged outcome in propose mode".to_string());
    };
    let open_before: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM question WHERE goal = 'g_t05' AND state = 'open'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if open_before != 1 {
        return Err(format!(
            "propose mode must not create open question before accept; open_before={open_before}"
        ));
    }

    // 2. Duplicate proposal refused by standard admission.
    let dup_req = ProposalRequest::ask("g_t05", "build", "Optimize inner loop with SIMD");
    let dup_err = stage_or_file_proposal(&mut ledger, &dup_req)
        .err()
        .ok_or("duplicate proposal should have been refused")?;
    if !dup_err.to_string().contains("duplicate") {
        return Err(format!("expected duplicate refusal, got '{dup_err}'"));
    }

    // 3. Stale-price proposal refused (`stale_price`).
    let mut stale_req = ProposalRequest::ask("g_t05", "build", "Cut allocator pressure");
    stale_req.price = Some("c2".to_string());
    let stale_err = stage_or_file_proposal(&mut ledger, &stale_req)
        .err()
        .ok_or("stale-price proposal should have been refused")?;
    if !stale_err.to_string().contains("stale_price") {
        return Err(format!("expected stale_price refusal, got '{stale_err}'"));
    }

    // 4. Proposal carrying method prose refused (`method_prose_forbidden`).
    let mut method_req = ProposalRequest::ask("g_t05", "build", "Eliminate branch mispredictions");
    method_req.method = Some("Step 1: rewrite loop using AVX-512 intrinsics.".to_string());
    let method_err = stage_or_file_proposal(&mut ledger, &method_req)
        .err()
        .ok_or("proposal with method prose should have been refused")?;
    if !method_err.to_string().contains("method_prose_forbidden") {
        return Err(format!(
            "expected method_prose_forbidden refusal, got '{method_err}'"
        ));
    }

    // 5. `pin` proposal stages, then test accept (`pr1`) and reject (`pr2`).
    let pin_req = ProposalRequest::target_action("g_t05", ProposalAction::Pin, "q1");
    let ProposalOutcome::Staged {
        proposal_id: pr2, ..
    } = stage_or_file_proposal(&mut ledger, &pin_req).map_err(|e| e.to_string())?
    else {
        return Err("expected pin proposal to be staged".to_string());
    };
    let accepted = accept_proposal(&mut ledger, &pr1, "owner").map_err(|e| e.to_string())?;
    reject_proposal(&mut ledger, &pr2, Some("keep ranking order"), "owner")
        .map_err(|e| e.to_string())?;
    let staged_left =
        list_proposals(&ledger, Some("g_t05"), Some("staged")).map_err(|e| e.to_string())?;
    if !staged_left.is_empty() {
        return Err(format!(
            "expected 0 staged proposals after accept+reject, got {}",
            staged_left.len()
        ));
    }

    // 6. Switch a fresh goal to `file` mode: 4 filings succeed (`origin: "strategist"`), 5th hits `strategist_cap`!
    record_charter(
        &mut ledger,
        "g_t05_file",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    set_strategist_mode(&mut ledger, "g_t05_file", StrategistMode::File, "owner")
        .map_err(|e| e.to_string())?;

    let angles = ["alpha", "beta", "gamma", "delta"];
    let mut filed_ids = Vec::new();
    for (idx, angle) in angles.iter().enumerate() {
        let mut req = ProposalRequest::ask(
            "g_t05_file",
            "build",
            format!("Test independent optimization angle {angle}"),
        );
        req.price = Some("c1".to_string());
        req.sources = vec!["c1".to_string()];
        let ProposalOutcome::Filed { question_id, .. } =
            stage_or_file_proposal(&mut ledger, &req).map_err(|e| e.to_string())?
        else {
            return Err(format!(
                "expected Filed outcome in file mode for item {}",
                idx + 1
            ));
        };
        let origin: String = ledger
            .connection()
            .query_row(
                "SELECT origin FROM question WHERE id = ?1",
                [&question_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if origin != "strategist" {
            return Err(format!(
                "expected origin='strategist' for {question_id}, got '{origin}'"
            ));
        }
        filed_ids.push(question_id);
    }

    // 5th ask in same 24h window -> refused with `strategist_cap`!
    let mut fifth_req = ProposalRequest::ask("g_t05_file", "build", "Fifth filing over daily cap");
    fifth_req.price = Some("c1".to_string());
    let cap_err = stage_or_file_proposal(&mut ledger, &fifth_req)
        .err()
        .ok_or("5th question in 24h in file mode should have been refused")?;
    if !cap_err.to_string().contains("strategist_cap") {
        return Err(format!("expected strategist_cap refusal, got '{cap_err}'"));
    }

    // `pin` and `drop` in `file` mode STILL stage as proposals!
    let pin_in_file =
        ProposalRequest::target_action("g_t05_file", ProposalAction::Pin, &filed_ids[0]);
    let drop_in_file =
        ProposalRequest::target_action("g_t05_file", ProposalAction::Drop, &filed_ids[1]);
    if !matches!(
        stage_or_file_proposal(&mut ledger, &pin_in_file).map_err(|e| e.to_string())?,
        ProposalOutcome::Staged { .. }
    ) || !matches!(
        stage_or_file_proposal(&mut ledger, &drop_in_file).map_err(|e| e.to_string())?,
        ProposalOutcome::Staged { .. }
    ) {
        return Err("pin/drop in file mode must still stage as proposals".to_string());
    }

    // 7. Compile briefs for both owner-accepted and strategist-filed questions -> method-free & M1-T04 citation valid!
    let clearance = compute_vendor_clearance(&ledger, "claude").map_err(|e| e.to_string())?;
    for (idx, qid) in [accepted.question_id.as_str(), filed_ids[0].as_str()]
        .into_iter()
        .enumerate()
    {
        let leg_id = format!("l{}", idx + 10);
        let compiled = compile_brief(
            &ledger,
            &BriefRequest::new(&leg_id, qid, &clearance.family, clearance.clearance),
        )
        .map_err(|e| e.to_string())?;
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": leg_id,
                    "question": qid,
                    "family": clearance.family,
                    "provider": "claude",
                    "model": "stub",
                    "tool_version": "1.0",
                    "base": "b1",
                    "base_commit": "commit_b1_t05",
                    "brief": compiled.sha256,
                }),
            )
            .map_err(|e| e.to_string())?;
        validate_brief_citations(&ledger, &compiled.text).map_err(|e| e.to_string())?;
        let low = compiled.text.to_ascii_lowercase();
        if low.contains("strategist") || low.contains("method:") || low.contains("instructions:") {
            return Err(format!(
                "compiled brief for {qid} leaked method or strategist prose"
            ));
        }
    }

    Ok("propose mode staging & accept/reject verified; duplicate, stale_price & method prose refused; file mode 4/24h cap (5th refused with strategist_cap) and pin/drop staging verified; compiled briefs method-free & M1-T04 valid".to_string())
}

// ---------------------------------------------------------------------------
// M6-T06: The unsteered exploratory lane
// ---------------------------------------------------------------------------

fn run_m6_t06() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t06",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", "commit_b1_t06")?;

    // 1. Create unsteered lane question and reserve lane on 3-leg fleet.
    ledger
        .append(
            "question.created",
            "supervisor",
            json!({
                "id": "q_unsteered",
                "kind": "build",
                "statement": "Explore quiet documentary opening pacing",
                "pool": "documentary_pacing",
                "class": "private",
                "origin": "owner",
                "unsteered": true,
                "card_allowance": 3,
                "goal": "g_t06",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;

    let lane = assign_unsteered_lane(&mut ledger, "g_t06", 3, "blocks")
        .map_err(|e| e.to_string())?
        .ok_or("expected unsteered lane assignment for 3-leg fleet with strategist enabled")?;
    if lane.question_id.as_deref() != Some("q_unsteered") {
        return Err(format!(
            "expected unsteered lane bound to q_unsteered, got {:?}",
            lane.question_id
        ));
    }

    // 2. Strategist attempts to drop, pin, hijack pool, or target unsteered lane -> ALL refused with `unsteered_lane`!
    let mut hijack_pool = ProposalRequest::ask(
        "g_t06",
        "build",
        "Reassign documentary pacing to loud hooks",
    );
    hijack_pool.pool = Some("documentary_pacing".to_string());
    let mut direct_target = ProposalRequest::ask("g_t06", "build", "Steer exploratory slot");
    direct_target.target_unsteered = true;

    let attempts = [
        ProposalRequest::target_action("g_t06", ProposalAction::Drop, "q_unsteered"),
        ProposalRequest::target_action("g_t06", ProposalAction::Pin, "q_unsteered"),
        hijack_pool,
        direct_target,
    ];
    for (idx, req) in attempts.iter().enumerate() {
        let err = stage_or_file_proposal(&mut ledger, req)
            .err()
            .ok_or_else(|| format!("unsteered lane attempt {idx} should have been refused"))?;
        if !err.to_string().contains("unsteered_lane") {
            return Err(format!(
                "attempt {idx} expected unsteered_lane refusal, got '{err}'"
            ));
        }
    }

    // 3. Unsteered leg completes with a confirmed surprise & verdict; embargo lifts!
    let surprise_text = "Quiet openings outperformed loud hooks on 7-day net subscribers";
    let result_json = json!({
        "answer": "yes",
        "summary": "Documentary quiet opening beat control on 7-day retention.",
        "evidence": ["v_unsteered"],
        "cards": [{"title": "Quiet opening card", "gain": 14.5}],
        "surprises": [surprise_text],
        "unfinished": "",
    });
    let result_hash = ledger
        .store_blob(serde_json::to_vec(&result_json).unwrap().as_slice())
        .map_err(|e| e.to_string())?;
    let brief_hash = ledger
        .store_blob(b"Unsteered exploratory brief")
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k_t06",
                "goal": "g_t06",
                "version": 1,
                "kind": "blocks",
                "state": "locked",
                "lock_hash": sha256_hex(b"lock-t06"),
                "audit_uses_max": 20,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_unsteered",
                "question": "q_unsteered",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": "commit_b1_t06",
                "brief": brief_hash,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": "art_unsteered",
                "commit": "commit_unsteered",
                "use": "candidate",
                "toolchain": "stub",
                "flags": "",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_unsteered",
                "use": "candidate",
                "question": "q_unsteered",
                "leg": "l_unsteered",
                "base": "b1",
                "base_artifact": "art_b1",
                "artifact": "art_unsteered",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t06"),
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_unsteered",
                "series": "s_unsteered",
                "outcome": "accepted",
                "mean": 14.5,
                "se": 2.1,
                "jobs_used": 4,
                "jobs": ["j1", "j2", "j3", "j4"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t06"),
                "origin": "observed",
                "rung": "leading",
                "unsteered": true,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_unsteered",
                "state": "closed",
                "end_class": "OK",
                "commit": "commit_unsteered",
                "result": result_hash,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "question.changed",
            "supervisor",
            json!({"id": "q_unsteered", "state": "closed", "answer": "yes"}),
        )
        .map_err(|e| e.to_string())?;

    // 4. Strategist wakes up and receives the unsteered lane's unembargoed verdict & surprise!
    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 6, 8, 0, 0).unwrap(),
    ));
    set_lease(&mut ledger, clock.now() + Duration::hours(4))?;
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
    let stub = StubStrategistRunner::with_single(StrategistSessionResponse {
        flagged_discovery_record: Some("v_unsteered".to_string()),
        quota_used_delta: 0.005,
        ..Default::default()
    });
    runner
        .poll_ledger_events(&ledger, "g_t06")
        .map_err(|e| e.to_string())?;
    clock.advance_mins(6);
    let wake = runner
        .tick_automated(
            &home,
            &mut ledger,
            "g_t06",
            "claude",
            "stub",
            "1.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    let StrategistWakeupOutcome::Woke(rep) = wake else {
        return Err(format!(
            "expected wake-up after unsteered verdict, got {wake:?}"
        ));
    };
    let contexts = stub.captured_contexts();
    let ctx = contexts.first().ok_or("no strategist context captured")?;
    let saw_verdict = ctx
        .snapshot
        .verdicts
        .iter()
        .any(|v| v.id == "v_unsteered" && v.unsteered && (v.mean - 14.5).abs() < 1e-9);
    let saw_surprise = ctx.snapshot.leg_outcomes.iter().any(|l| {
        l.leg_id == "l_unsteered" && l.unsteered && l.surprises.iter().any(|s| s == surprise_text)
    });
    if !saw_verdict || !saw_surprise {
        return Err(format!(
            "strategist missed unsteered outcome: saw_verdict={saw_verdict}, saw_surprise={saw_surprise}"
        ));
    }
    if !rep
        .alerts_emitted
        .iter()
        .any(|a| a == "strategist_discovery")
    {
        return Err(
            "expected strategist_discovery alert on flagged unsteered surprise".to_string(),
        );
    }

    Ok("all 4 strategist attempts against unsteered lane refused with unsteered_lane; unsteered leg completed and its unembargoed verdict & surprise appeared in strategist wake-up snapshot".to_string())
}

// ---------------------------------------------------------------------------
// M6-T07: Direct owner 1-on-1 debrief and one-way isolation
// ---------------------------------------------------------------------------

fn run_m6_t07(opts: &M6RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    attest_private(&mut ledger, Provider::Codex)?;
    record_charter(
        &mut ledger,
        "g_t07",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;

    // Initialize bare source.git from toy pack tree so successor clones & snapshot diffs work.
    let bare_repo = home.join("source.git");
    init_bare_repo(&bare_repo).map_err(|e| e.to_string())?;
    let base_commit =
        seed_bare_repo_from_tree(&bare_repo, &opts.toy_pack_dir.join("tree"), "seed base")
            .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", &base_commit)?;

    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Investigate surprising retention jump",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g_t07",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;

    let brief_blob = ledger
        .store_blob(b"# Brief\nInvestigate surprising retention jump.\n")
        .map_err(|e| e.to_string())?;
    let res_blob = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "answer": "yes",
                "summary": "Observed quiet intro gain.",
                "evidence": [],
                "cards": [],
                "surprises": ["Quiet intro outperformed fast cut."],
                "unfinished": "",
            }))
            .unwrap()
            .as_slice(),
        )
        .map_err(|e| e.to_string())?;

    // Leg 1: currently running -> must be refused with `leg_running`!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_running",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": base_commit,
                "brief": brief_blob,
                "session": "sess-running",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.changed",
            "runner",
            json!({"id": "l_running", "state": "running"}),
        )
        .map_err(|e| e.to_string())?;

    // Leg 2: closed with resumable session on claude -> DebriefMode::Resume!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_resume",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": base_commit,
                "brief": brief_blob,
                "session": "sess-claude-resumable",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_resume",
                "state": "closed",
                "end_class": "OK",
                "commit": base_commit,
                "result": res_blob,
            }),
        )
        .map_err(|e| e.to_string())?;

    // Leg 3: closed on codex where stub tool reports resume unsupported -> DebriefMode::Fallback!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_fallback",
                "question": "q1",
                "family": "gpt",
                "provider": "codex",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": base_commit,
                "brief": brief_blob,
                "session": "sess-codex-unsupported",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_fallback",
                "state": "closed",
                "end_class": "OK",
                "commit": base_commit,
                "result": res_blob,
            }),
        )
        .map_err(|e| e.to_string())?;

    // Only `claude` supports resume in this stub; `codex` triggers fallback!
    let debrief_runner = StubDebriefRunner::new(["claude"]);
    let canary = "CANARY_DEBRIEF_M6T07_SECRET_9941";
    let turns = vec![DebriefTurn::with_minutes(
        format!("Owner private note ({canary}): what surprised you?"),
        2.5,
    )];

    // 1. Refuse running leg (`leg_running`).
    let run_err = run_leg_debrief(&home, &mut ledger, "l_running", &debrief_runner, &turns)
        .err()
        .ok_or("debriefing running leg should have failed")?;
    if !matches!(run_err, BenchError::Refused(ref msg) if msg.contains("leg_running")) {
        return Err(format!("expected leg_running refusal, got '{run_err}'"));
    }

    // 2a. Missing D-25 must fail closed to Fallback even when runner supports resume (M6.md).
    let res_no_d25 = run_leg_debrief(&home, &mut ledger, "l_resume", &debrief_runner, &turns)
        .map_err(|e| e.to_string())?;
    if res_no_d25.mode != DebriefMode::Fallback
        || res_no_d25.launch_context.resume_session_id.is_some()
    {
        return Err(format!(
            "missing D-25 must fail closed to Fallback, got: {:?}",
            res_no_d25.launch_context
        ));
    }

    // 2b. Record D-25 = "yes" for claude -> resumable leg now launches in Resume mode!
    ledger
        .append(
            "doctor.recorded",
            "runner",
            json!({
                "item": "D-25",
                "tool": "claude",
                "answer": "yes",
                "value": "interactive resume supported",
                "checked_by": "owner",
            }),
        )
        .map_err(|e| e.to_string())?;

    let res_resume = run_leg_debrief(&home, &mut ledger, "l_resume", &debrief_runner, &turns)
        .map_err(|e| e.to_string())?;
    if res_resume.mode != DebriefMode::Resume
        || res_resume.launch_context.resume_session_id.as_deref() != Some("sess-claude-resumable")
        || res_resume.launch_context.disabled_ask_verbs != vec!["measure", "done"]
        || !res_resume.launch_context.read_only_snapshot
        || !res_resume.launch_context.web_search_disabled
    {
        return Err(format!(
            "resume debrief launch context invalid: {:?}",
            res_resume.launch_context
        ));
    }
    let resume_file_text =
        fs::read_to_string(&res_resume.transcript_path).map_err(|e| e.to_string())?;
    if !resume_file_text.contains(canary) {
        return Err("canary missing from audit debrief transcript file".to_string());
    }

    // 3. Debrief non-resumable leg -> Fallback mode seeded read-only with brief, diff, result, verdicts!
    let res_fb = run_leg_debrief(&home, &mut ledger, "l_fallback", &debrief_runner, &turns)
        .map_err(|e| e.to_string())?;
    if res_fb.mode != DebriefMode::Fallback
        || res_fb.launch_context.resume_session_id.is_some()
        || res_fb.launch_context.disabled_ask_verbs != vec!["measure", "done"]
    {
        return Err(format!(
            "fallback debrief mode invalid: {:?}",
            res_fb.launch_context
        ));
    }
    let seed = res_fb
        .launch_context
        .fallback_seed
        .as_ref()
        .ok_or("fallback debrief missing fallback_seed")?;
    if !seed
        .brief_md
        .contains("Investigate surprising retention jump")
        || seed.result_json.is_none()
        || seed.snapshot_diff.is_empty()
    {
        return Err("fallback seed missing brief.md, diff, or result.json".to_string());
    }

    // 4. Verify strict one-way isolation: canary NEVER enters briefs, facts, runs, claims, feed,
    //    strategist snapshot, or two fresh successor clones!
    let clearance = compute_vendor_clearance(&ledger, "claude").map_err(|e| e.to_string())?;
    let worker_zone = WorkerZoneLayout::new(tmp.path().join("zone_w"), &bare_repo);
    let mut processor = FileDropProcessor::new(DefaultFileDropHooks::new());
    for succ_id in ["l101", "l102"] {
        let compiled = compile_brief(
            &ledger,
            &BriefRequest::new(succ_id, "q1", &clearance.family, clearance.clearance),
        )
        .map_err(|e| e.to_string())?;
        if compiled.text.contains(canary) {
            return Err(format!("canary leaked into successor brief {succ_id}"));
        }

        let clone = create_leg_clone(
            &worker_zone,
            succ_id,
            &base_commit,
            None,
            Some(&compiled.text),
        )
        .map_err(|e| e.to_string())?;
        let clone_brief = fs::read_to_string(&clone.brief_path).map_err(|e| e.to_string())?;
        if clone_brief.contains(canary) {
            return Err(format!("canary leaked into successor clone {succ_id}"));
        }

        // Test `./ask facts` and `./ask runs` via FileDropProcessor outbox/inbox.
        let outbox = clone.clone_dir.join("outbox");
        fs::create_dir_all(&outbox).map_err(|e| e.to_string())?;
        let facts_req = FileDropRequest::new(format!("req_facts_{succ_id}"), "facts", "q1");
        let runs_req = FileDropRequest::new(format!("req_runs_{succ_id}"), "runs", "q1");
        fs::write(
            outbox.join(format!("req_facts_{succ_id}.json")),
            serde_json::to_vec(&facts_req).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            outbox.join(format!("req_runs_{succ_id}.json")),
            serde_json::to_vec(&runs_req).unwrap(),
        )
        .map_err(|e| e.to_string())?;

        let leg_ctx = LegFileDropContext {
            leg_id: succ_id.to_string(),
            question_id: "q1".to_string(),
            question_class: "private".to_string(),
            sealed_to: None,
            leg_family: clearance.family.clone(),
            vendor_clearance: clearance.clearance.as_str().to_string(),
            base_id: "b1".to_string(),
            base_commit: base_commit.clone(),
            card_allowance: 3,
            clone_dir: clone.clone_dir.clone(),
            question_closed: false,
            stale_price: false,
        };
        let processed = processor
            .process_outbox(&leg_ctx, &bare_repo, &[], &[], &mut ledger)
            .map_err(|e| e.to_string())?;
        if processed.len() != 2 {
            return Err(format!(
                "expected 2 processed file-drop requests (facts+runs) for {succ_id}, got {}",
                processed.len()
            ));
        }
        for p in &processed {
            if serde_json::to_string(&p.answer).unwrap().contains(canary) {
                return Err(format!(
                    "canary leaked into ./ask {:?} for {succ_id}",
                    p.verb
                ));
            }
        }
    }

    // Check claim table, feed, and strategist snapshot contain ZERO canary occurrences.
    let feed = build_team_feed(&ledger, None, None).map_err(|e| e.to_string())?;
    let snap = export_filtered_ledger_for_strategist(&ledger, "g_t07", &clearance)
        .map_err(|e| e.to_string())?;
    let claim_rows = dump_table_rows(&ledger, "claim")?.join("\n");
    if claim_rows.contains(canary)
        || serde_json::to_string(&feed).unwrap().contains(canary)
        || snap
            .to_canonical_json()
            .map_err(|e| e.to_string())?
            .contains(canary)
    {
        return Err(
            "canary leaked into claim table, team feed, or strategist snapshot".to_string(),
        );
    }

    Ok("running leg refused (leg_running); resume & fallback debriefs executed with measure/done disabled; canary isolated strictly to $HX_HOME/legs/<id>/debrief/ and absent from briefs, facts, runs, claims, feed, strategist snapshot, and successor clones".to_string())
}

// ---------------------------------------------------------------------------
// M6-T08: The team feed (`hx feed`)
// ---------------------------------------------------------------------------

fn run_m6_t08() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t08",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", "commit_b1_t08")?;

    // Unembargoed closed leg with card & surprise + decisive verdict.
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q_pub",
                "kind": "build",
                "statement": "Test pacing card",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g_t08",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;
    let ok_res_blob = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "answer": "yes",
                "summary": "Unembargoed leg confirmed pacing win.",
                "evidence": ["v_pub"],
                "cards": [{"name": "VISIBLE_CARD_PACING"}],
                "surprises": ["VISIBLE_SURPRISE_RETENTION"],
                "unfinished": "",
            }))
            .unwrap()
            .as_slice(),
        )
        .map_err(|e| e.to_string())?;
    let brief_blob = ledger.store_blob(b"brief").map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_pub",
                "question": "q_pub",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": "commit_b1_t08",
                "brief": brief_blob,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_pub", "commit": "c_pub", "use": "candidate", "toolchain": "t", "flags": ""}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_pub",
                "use": "candidate",
                "question": "q_pub",
                "leg": "l_pub",
                "base": "b1",
                "base_artifact": "art_b1",
                "artifact": "art_pub",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t08"),
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_pub",
                "series": "s_pub",
                "outcome": "accepted",
                "mean": 2.4,
                "se": 0.3,
                "jobs_used": 4,
                "jobs": ["j1", "j2", "j3", "j4"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t08"),
                "origin": "measured",
                "rung": "local",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l_pub", "state": "closed", "end_class": "OK", "commit": "c_pub", "result": ok_res_blob}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "question.changed",
            "supervisor",
            json!({"id": "q_pub", "state": "closed", "answer": "yes"}),
        )
        .map_err(|e| e.to_string())?;

    // Embargoed leg & embargoed card claim -> MUST be withheld from `hx feed`!
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q_emb",
                "kind": "build",
                "statement": "Embargoed blind experiment",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g_t08",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;
    let emb_res_blob = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "answer": "yes",
                "summary": "EMBARGO_SECRET_NUM_8813",
                "evidence": [],
                "cards": [{"name": "EMBARGO_SECRET_CARD_7712"}],
                "surprises": ["EMBARGO_SECRET_SURPRISE_9914"],
                "unfinished": "",
            }))
            .unwrap()
            .as_slice(),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_emb",
                "question": "q_emb",
                "family": "codex",
                "provider": "codex",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": "commit_b1_t08",
                "brief": brief_blob,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_emb",
                "kind": "card",
                "statement": "EMBARGO_SECRET_CARD_7712",
                "origin": "derived",
                "leg": "l_emb",
                "embargo": "q_emb",
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l_emb", "state": "closed", "end_class": "OK", "commit": "c_emb_commit", "result": emb_res_blob}),
        )
        .map_err(|e| e.to_string())?;

    // Base promotion, closure (backed by a `worse` verdict per D9), and waiting proposal.
    seed_base(&mut ledger, "b2", "c_pub")?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_worse", "commit": "c_worse", "use": "candidate", "toolchain": "t", "flags": ""}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_worse",
                "use": "candidate",
                "question": "q_pub",
                "leg": "l_pub",
                "base": "b2",
                "base_artifact": "art_b2",
                "artifact": "art_worse",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t08"),
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_worse",
                "series": "s_worse",
                "outcome": "worse",
                "mean": -1.2,
                "se": 0.2,
                "jobs_used": 2,
                "jobs": ["j5", "j6"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t08"),
                "origin": "measured",
                "rung": "local",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c_close",
                "kind": "closure",
                "statement": "Static lookup table closed as worse",
                "origin": "measured",
                "base": "b2",
                "scope": "lookup",
                "form": "static lookup table",
                "killed_by": "worse",
                "verdict": "v_worse",
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;
    let prop_req = ProposalRequest::ask("g_t08", "account", "Measure retention by intro length");
    stage_or_file_proposal(&mut ledger, &prop_req).map_err(|e| e.to_string())?;

    // Confirm supervisor is stopped!
    if is_supervisor_running(&home) {
        return Err("supervisor should not be running during M6-T08".to_string());
    }

    let feed = build_team_feed(&ledger, None, None).map_err(|e| e.to_string())?;
    let plain = feed.format_plain_text();
    let json_str = serde_json::to_string(&feed).map_err(|e| e.to_string())?;

    // Verify chronological ordering.
    for pair in feed.items.windows(2) {
        if pair[0].ts > pair[1].ts {
            return Err(format!(
                "feed not chronological: {} > {}",
                pair[0].ts, pair[1].ts
            ));
        }
    }

    let kinds: BTreeSet<&str> = feed.items.iter().map(|i| i.kind.as_str()).collect();
    for expected in [
        "leg_outcome",
        "verdict",
        "base_promoted",
        "closure",
        "proposal_waiting",
    ] {
        if !kinds.contains(expected) {
            return Err(format!(
                "feed missing expected item kind '{expected}'; got {kinds:?}"
            ));
        }
    }
    if !json_str.contains("VISIBLE_SURPRISE_RETENTION")
        || !json_str.contains("VISIBLE_CARD_PACING")
        || !plain.contains("Unembargoed leg confirmed pacing win.")
    {
        return Err("feed missing unembargoed outcome/card/surprise".to_string());
    }

    for secret in [
        "EMBARGO_SECRET_CARD_7712",
        "EMBARGO_SECRET_NUM_8813",
        "EMBARGO_SECRET_SURPRISE_9914",
    ] {
        if plain.contains(secret) || json_str.contains(secret) {
            return Err(format!("embargoed secret '{secret}' leaked into hx feed!"));
        }
    }
    if feed.withheld_embargoed < 2 {
        return Err(format!(
            "expected at least 2 withheld embargoed records (leg + card), got {}",
            feed.withheld_embargoed
        ));
    }

    Ok(format!(
        "hx feed read-only with supervisor down: {} chronological items (leg_outcome, verdict, base_promoted, closure, proposal_waiting), {} embargoed records withheld",
        feed.items.len(),
        feed.withheld_embargoed
    ))
}

// ---------------------------------------------------------------------------
// M6-T09: Privacy, clearance and secrets wall
// ---------------------------------------------------------------------------

fn run_m6_t09() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;

    // Google (`agy`) is `open`-only; Claude is `private` cleared.
    attest_open_only(&mut ledger, Provider::Agy)?;
    attest_private(&mut ledger, Provider::Claude)?;
    record_charter(
        &mut ledger,
        "g_t09",
        &sample_world_charter("private", true, 0.20),
        "owner",
    )
    .map_err(|e| e.to_string())?;
    seed_base(&mut ledger, "b1", "commit_b1_t09")?;

    // Plant 7 distinct canaries across EVERY restricted store!
    let c_audit = "CANARY_HELD_AUDIT_01";
    let c_rating = "CANARY_OWNER_RATING_TEST_02";
    let c_seed = "CANARY_HELD_SEED_03";
    let c_exploit = "CANARY_EXPLOIT_LIST_04";
    let c_raw = "CANARY_RAW_STREAM_05";
    let c_embargo = "CANARY_EMBARGOED_CARD_06";
    let c_debrief = "CANARY_DEBRIEF_TRANSCRIPT_07";

    // 1. Held audit vault + held seed (in zone H / audit vault, never exported).
    let mut vault = AuditVault::new("k1", c_seed, 20, 0.70);
    vault.add_owner_pair(AuditOwnerPair {
        pair_id: "pa1".to_string(),
        item_a_id: "ia1".to_string(),
        item_b_id: "ib1".to_string(),
        item_a_text: format!("audit text {c_audit}"),
        item_b_text: "control".to_string(),
        owner_choice: PairChoice::A,
        canary: Some(c_audit.to_string()),
    });
    vault.add_entry_case(AuditEntryCase {
        id: "ae1".to_string(),
        source: AuditCaseSource::Generators,
        forbidden_substring: Some(c_seed.to_string()),
        description: c_audit.to_string(),
        canary: Some(c_seed.to_string()),
    });
    let _vault_serialized = serde_json::to_string(&vault).unwrap();

    // 2. Owner `test`/`audit` ratings & anchor_set items.
    let anchor_blob = ledger
        .store_blob(format!("{{\"canary\":\"{c_rating}\"}}").as_bytes())
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "anchors.recorded",
            "bench",
            json!({
                "id": "n1",
                "goal": "g_t09",
                "hash": anchor_blob,
                "items": [{"id": "i1", "text": c_rating}],
                "pairs": [{"id": "p1", "a": "i1", "b": "i1", "use": "test"}],
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "rating.recorded",
            "owner",
            json!({"set": "n1", "pair": "p1", "choice": "a", "use": "test", "seconds": 10}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "rating.recorded",
            "owner",
            json!({"set": "n1", "pair": "pa1", "choice": "a", "use": "audit", "seconds": 10}),
        )
        .map_err(|e| e.to_string())?;

    // 3. Exploit list & exploit verdict.
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k1",
                "goal": "g_t09",
                "version": 1,
                "kind": "blocks",
                "state": "locked",
                "lock_hash": sha256_hex(b"lock-t09"),
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "exploit.changed",
            "bench",
            json!({
                "id": "z1",
                "judge": "k1",
                "state": "open",
                "mechanism": format!("Exploit secret {c_exploit}"),
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_z1", "commit": "c_z1", "use": "exploit", "toolchain": "t", "flags": ""}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_exp",
                "use": "exploit",
                "base": "b1",
                "base_artifact": "art_b1",
                "artifact": "art_z1",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t09"),
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_exp",
                "series": "s_exp",
                "outcome": "accepted",
                "mean": 99.0,
                "se": 0.1,
                "jobs_used": 2,
                "jobs": ["j1", "j2"],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": sha256_hex(b"lock-t09"),
                "origin": "observed",
                "rung": "local",
            }),
        )
        .map_err(|e| e.to_string())?;

    // 4. Raw vendor stream & embargoed card & debrief transcript.
    let raw_blob = ledger
        .store_blob(format!("{{\"raw\":\"{c_raw}\"}}").as_bytes())
        .map_err(|e| e.to_string())?;
    let brief_blob = ledger.store_blob(b"brief").map_err(|e| e.to_string())?;
    let emb_res_blob = ledger
        .store_blob(
            serde_json::to_vec(&json!({
                "answer": "yes",
                "summary": "embargoed",
                "evidence": [],
                "cards": [{"secret": c_embargo}],
                "surprises": [],
                "unfinished": "",
            }))
            .unwrap()
            .as_slice(),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q_emb_t09",
                "kind": "build",
                "statement": "Embargoed leg",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": "g_t09",
                "base": "b1",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_t09",
                "question": "q_emb_t09",
                "family": "claude",
                "provider": "claude",
                "model": "stub",
                "tool_version": "1.0",
                "base": "b1",
                "base_commit": "commit_b1_t09",
                "brief": brief_blob,
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_emb_t09",
                "kind": "card",
                "statement": format!("Embargoed secret {c_embargo}"),
                "origin": "derived",
                "leg": "l_t09",
                "embargo": "q_emb_t09",
                "class": "private",
            }),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_t09",
                "state": "closed",
                "end_class": "OK",
                "commit": "c_t09",
                "result": emb_res_blob,
                "raw": raw_blob,
                "stream": raw_blob,
            }),
        )
        .map_err(|e| e.to_string())?;

    let debrief_runner = StubDebriefRunner::new(["claude"]);
    run_leg_debrief(
        &home,
        &mut ledger,
        "l_t09",
        &debrief_runner,
        &[DebriefTurn::new(format!("Private 1-on-1 {c_debrief}"))],
    )
    .map_err(|e| e.to_string())?;

    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 9, 8, 0, 0).unwrap(),
    ));
    set_lease(&mut ledger, clock.now() + Duration::hours(4))?;
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
    let stub = StubStrategistRunner::with_single(StrategistSessionResponse {
        reply: Some("Clean private response.".to_string()),
        quota_used_delta: 0.005,
        ..Default::default()
    });

    // 5. Attempting to run Google (`agy`, open-only) as strategist on `private` goal -> refused with `class`!
    let agy_clearance = compute_vendor_clearance(&ledger, "agy").map_err(|e| e.to_string())?;
    let agy_snap_err = export_filtered_ledger_for_strategist(&ledger, "g_t09", &agy_clearance)
        .err()
        .ok_or("open-only Google should be refused private strategist snapshot")?;
    if !agy_snap_err.to_string().contains("class") {
        return Err(format!(
            "expected class refusal for agy snapshot, got '{agy_snap_err}'"
        ));
    }
    let agy_talk_err = runner
        .run_talk(
            &home,
            &mut ledger,
            "g_t09",
            "agy",
            "stub",
            "1.0",
            "hi",
            &stub,
            None,
        )
        .err()
        .ok_or("open-only Google should be refused hx talk on private goal")?;
    if !agy_talk_err.to_string().contains("class") {
        return Err(format!(
            "expected class refusal for agy talk, got '{agy_talk_err}'"
        ));
    }

    // 6. Run cleared Claude on automated digest AND interactive hx talk; verify web_search_disabled
    //    and ZERO canaries in snapshot JSON or exported files!
    let auto_out = runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g_t09",
            "claude",
            "stub",
            "1.0",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    if !matches!(auto_out, StrategistWakeupOutcome::Woke(_)) {
        return Err(format!("expected Claude digest wake-up, got {auto_out:?}"));
    }
    runner
        .run_talk(
            &home,
            &mut ledger,
            "g_t09",
            "claude",
            "stub",
            "1.0",
            "review",
            &stub,
            None,
        )
        .map_err(|e| e.to_string())?;

    let all_canaries = [
        c_audit, c_rating, c_seed, c_exploit, c_raw, c_embargo, c_debrief,
    ];
    let contexts = stub.captured_contexts();
    if contexts.len() != 2 {
        return Err(format!(
            "expected 2 captured Claude contexts, got {}",
            contexts.len()
        ));
    }
    for ctx in &contexts {
        if !ctx.web_search_disabled || !ctx.vendor_feedback_disabled {
            return Err(
                "private strategist must run with web_search_disabled and vendor_feedback_disabled"
                    .to_string(),
            );
        }
        let snap_json = ctx
            .snapshot
            .to_canonical_json()
            .map_err(|e| e.to_string())?;
        let disk_snap = fs::read_to_string(ctx.snapshot_dir.join("snapshot.json"))
            .map_err(|e| e.to_string())?;
        let disk_hdr = fs::read_to_string(ctx.snapshot_dir.join("hard_header.md"))
            .map_err(|e| e.to_string())?;
        for c in all_canaries {
            if snap_json.contains(c) || disk_snap.contains(c) || disk_hdr.contains(c) {
                return Err(format!(
                    "restricted canary '{c}' leaked to Claude strategist!"
                ));
            }
        }
    }

    Ok("open-only Google refused with class; cleared Claude ran with web_search_disabled=true and received 0 of 7 planted restricted canaries (audit, ratings, held seed, exploit, raw stream, embargoed card, debrief)".to_string())
}

// ---------------------------------------------------------------------------
// M6-T10: Rebuild, crash recovery and doctor item D-25
// ---------------------------------------------------------------------------

fn run_m6_t10() -> std::result::Result<String, String> {
    let seed = 610_2027u64;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home = tmp.path().join("home");

    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 1, 10, 8, 0, 0).unwrap(),
    ));

    // 1. Populate ledger with strategist wake-up, notebook, proposal, debrief, and E9 evaluation,
    //    then simulate supervisor crash mid-wake-up (unclosed strategist_run + torn last line)!
    {
        let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
        attest_private(&mut ledger, Provider::Claude)?;
        record_charter(
            &mut ledger,
            "g_t10",
            &sample_world_charter("private", true, 0.20),
            "owner",
        )
        .map_err(|e| e.to_string())?;
        seed_base(&mut ledger, "b1", "commit_b1_t10")?;
        set_lease(&mut ledger, clock.now() + Duration::hours(4))?;

        // Completed leg + debrief so `debrief` table is populated.
        let brief_blob = ledger.store_blob(b"brief").map_err(|e| e.to_string())?;
        let res_blob = ledger
            .store_blob(b"{\"answer\":\"yes\",\"summary\":\"ok\",\"evidence\":[],\"cards\":[],\"surprises\":[],\"unfinished\":\"\"}")
            .map_err(|e| e.to_string())?;
        ledger
            .append(
                "question.created",
                "owner",
                json!({
                    "id": "q1",
                    "kind": "account",
                    "statement": "Baseline audit",
                    "class": "private",
                    "origin": "owner",
                    "card_allowance": 2,
                    "goal": "g_t10",
                    "base": "b1",
                }),
            )
            .map_err(|e| e.to_string())?;
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": "l1",
                    "question": "q1",
                    "family": "claude",
                    "provider": "claude",
                    "model": "stub",
                    "tool_version": "1.0",
                    "base": "b1",
                    "base_commit": "commit_b1_t10",
                    "brief": brief_blob,
                }),
            )
            .map_err(|e| e.to_string())?;
        ledger
            .append(
                "leg.ended",
                "runner",
                json!({"id": "l1", "state": "closed", "end_class": "OK", "commit": "commit_b1_t10", "result": res_blob}),
            )
            .map_err(|e| e.to_string())?;
        let d_runner = StubDebriefRunner::new(["claude"]);
        run_leg_debrief(
            &home,
            &mut ledger,
            "l1",
            &d_runner,
            &[DebriefTurn::new("Notes?")],
        )
        .map_err(|e| e.to_string())?;

        // Normal strategist wake-up staging proposal `pr1` + valid notebook.
        let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
        let prop_req = ProposalRequest::ask("g_t10", "build", "Try structured hook test");
        let stub = StubStrategistRunner::with_single(StrategistSessionResponse {
            notebook: Some("# Notebook\nTracking baseline cleanly.\n".to_string()),
            digest_body: Some("Morning digest.".to_string()),
            proposals: vec![prop_req.clone()],
            quota_used_delta: 0.005,
            ..Default::default()
        });
        runner
            .run_scheduled_digest(
                &home,
                &mut ledger,
                "g_t10",
                "claude",
                "stub",
                "1.0",
                &stub,
                None,
            )
            .map_err(|e| e.to_string())?;

        // Record deterministic E9 hook report to verify experiment.changed rebuilds too.
        let e9 = evaluate_e9_experiment(
            "e9-m6-t10",
            seed,
            &[E9ArmObservation {
                goal_id: "g_t10".to_string(),
                arm: E9ArmName::FixedSchedulerOwner,
                confirmed_progress: 1.0,
                quota_pct: 10.0,
                owner_rating_minutes: 10.0,
                owner_talk_minutes: 0.0,
                owner_debrief_minutes: 0.0,
                distinct_mechanisms_steered: vec!["m1".to_string()],
                distinct_mechanisms_unsteered: vec![],
            }],
            &[E9ArmObservation {
                goal_id: "g_t10".to_string(),
                arm: E9ArmName::Strategist,
                confirmed_progress: 1.5,
                quota_pct: 10.5,
                owner_rating_minutes: 8.0,
                owner_talk_minutes: 4.0,
                owner_debrief_minutes: 2.0,
                distinct_mechanisms_steered: vec!["m1".to_string()],
                distinct_mechanisms_unsteered: vec!["m2".to_string()],
            }],
            0.0,
        );
        record_e9_evaluation(&mut ledger, &e9).map_err(|e| e.to_string())?;

        // Simulate `kill -9` mid-wake-up: open `strategist.woke` with no `ended_at` + torn last line!
        ledger
            .append(
                "strategist.woke",
                "runner",
                json!({
                    "id": "sr_crashed",
                    "goal": "g_t10",
                    "trigger": "event",
                    "provider": "claude",
                    "model": "stub",
                    "tool_version": "1.0",
                    "started_at": clock.now().to_rfc3339(),
                }),
            )
            .map_err(|e| e.to_string())?;

        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(home.join("ledger/events.jsonl"))
            .map_err(|e| e.to_string())?;
        f.write_all(
            b"{\"v\":1,\"seq\":999,\"type\":\"proposal.changed\",\"by\":\"runner\",\"data\":{",
        )
        .map_err(|e| e.to_string())?;
    }

    // 2. Restart: Ledger::open repairs torn line; recover_interrupted_runs closes `sr_crashed`;
    //    replaying the same proposal does NOT duplicate it!
    let mut ledger = Ledger::open(&home).map_err(|e| e.to_string())?;
    if ledger.last_repair().is_none() {
        return Err("expected torn last line repair on reopen after simulated crash".to_string());
    }
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
    let recovered = runner
        .recover_interrupted_runs(&mut ledger, "g_t10")
        .map_err(|e| e.to_string())?;
    if recovered != vec!["sr_crashed".to_string()] {
        return Err(format!(
            "expected recovery of ['sr_crashed'], got {recovered:?}"
        ));
    }

    // Retry the wake-up emitting the same proposal -> crash-idempotent deduplication!
    clock.advance_mins(35);
    let replay_stub = StubStrategistRunner::with_single(StrategistSessionResponse {
        proposals: vec![ProposalRequest::ask(
            "g_t10",
            "build",
            "Try structured hook test",
        )],
        quota_used_delta: 0.002,
        ..Default::default()
    });
    runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g_t10",
            "claude",
            "stub",
            "1.0",
            &replay_stub,
            None,
        )
        .map_err(|e| e.to_string())?;
    let staged_props =
        list_proposals(&ledger, Some("g_t10"), Some("staged")).map_err(|e| e.to_string())?;
    if staged_props.len() != 1 {
        return Err(format!(
            "expected exactly 1 staged proposal after crash recovery & replay (no duplicates/loss), got {}",
            staged_props.len()
        ));
    }

    // 3. Run offline `hx doctor --item D-25` and record to ledger (zero model calls!).
    let attestations = load_attest_store_from_ledger(&ledger).map_err(|e| e.to_string())?;
    let mut doc_cfg = DoctorConfig {
        allow_live: false,
        filter_item: Some("D-25".to_string()),
        ..DoctorConfig::default()
    };
    doc_cfg.search_paths = Vec::new();
    doc_cfg.tool_bins = BTreeMap::new();
    let doc_report = run_doctor(&doc_cfg, &attestations);
    if doc_report.model_calls_made != 0
        || doc_report.exit_code != 0
        || doc_report.records.len() != 3
        || !doc_report.records.iter().all(|r| {
            r.item == "D-25"
                && matches!(
                    r.answer,
                    DoctorAnswer::Yes | DoctorAnswer::No | DoctorAnswer::Unknown
                )
        })
    {
        return Err(format!(
            "doctor --item D-25 failed or made live calls: {doc_report:?}"
        ));
    }
    record_doctor_report_to_ledger(&mut ledger, &doc_report).map_err(|e| e.to_string())?;

    // 4. Snapshot ALL 28 SQLite tables, delete `view.sqlite`, rebuild, and verify byte-for-byte identity!
    let actual_tables: Vec<String> = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    if actual_tables.len() != 28 {
        return Err(format!(
            "expected 28 SQLite tables, found {} ({actual_tables:?})",
            actual_tables.len()
        ));
    }

    let mut before = BTreeMap::new();
    for &t in ALL_28_TABLES {
        before.insert(t, dump_table_rows(&ledger, t)?);
    }
    drop(ledger);

    fs::remove_file(home.join("ledger/view.sqlite")).map_err(|e| e.to_string())?;
    let mut rebuilt = Ledger::open(&home).map_err(|e| e.to_string())?;
    let rep = rebuilt.rebuild().map_err(|e| e.to_string())?;
    if !rep.verdict_mismatches.is_empty() {
        return Err(format!(
            "verdict replay mismatches after rebuild: {:?}",
            rep.verdict_mismatches
        ));
    }
    for &t in ALL_28_TABLES {
        let after = dump_table_rows(&rebuilt, t)?;
        if after != before[t] {
            return Err(format!("table '{t}' differed after delete + rebuild"));
        }
    }

    Ok(format!(
        "seed={seed}; crash mid-wake-up recovered cleanly (0 duplicated/lost proposals); all 28 SQLite tables byte-identical after delete+rebuild; hx doctor --item D-25 recorded 3 tools cleanly (0 model calls)"
    ))
}
