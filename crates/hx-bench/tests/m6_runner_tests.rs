//! Comprehensive offline acceptance tests for M6 Wave 2 runtime (`debrief.rs`,
//! `strategist_runner.rs`), M5-18 + M6 `doctor.rs` (D-19..D-25) & `morning.rs`,
//! and cross-goal judge freeze isolation (#113).
//!
//! Zero real model calls, zero live vendor plans, fixed seeds where applicable.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use hx_adapters::clock::{Clock, TestClock};
use hx_bench::alerts::MemoryAlertSink;
use hx_bench::debrief::{run_leg_debrief, DebriefMode, DebriefTurn, StubDebriefRunner};
use hx_bench::doctor::{
    format_doctor_report, load_attest_store_from_ledger, record_attest_to_ledger,
    record_doctor_report_to_ledger, run_doctor, AttestStore, AttestSubject, DoctorAnswer,
    DoctorConfig, Provider, DOCTOR_ITEMS,
};
use hx_bench::morning::{build_morning_view, format_status_one_screen, read_status_view};
use hx_bench::strategist_runner::{
    assign_unsteered_lane, evaluate_e9_experiment, record_e9_evaluation, E9ArmName,
    E9ArmObservation, StrategistAttemptedAction, StrategistRunner, StrategistRunnerConfig,
    StrategistSessionContext, StrategistSessionResponse, StrategistSessionRunner,
    StrategistWakeupBlockedReason, StrategistWakeupOutcome, StubStrategistRunner,
    UnsteeredLaneKind,
};
use hx_bench::worker_zone::{create_leg_clone, seed_bare_repo_from_tree, WorkerZoneLayout};
use hx_core::{
    build_hard_ledger_header, build_team_feed, compile_brief, compute_vendor_clearance,
    export_filtered_ledger_for_strategist, record_charter, set_strategist_enabled,
    set_strategist_mode, validate_brief_citations, BriefRequest, CharterState, DispatchGate,
    Ledger, PrivacyClass, ProposalAction, ProposalOutcome, ProposalRequest, RunsFilter,
    StrategistMode, HARD_HEADER_BEGIN, HARD_HEADER_END,
};
use serde_json::{json, Value};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn sample_private_charter(
    statement: &str,
    strategist_enabled: bool,
    strategist_share: f64,
) -> String {
    format!(
        r#"[goal]
statement = "{statement}"
horizon = "2027-12-31T00:00:00Z"
class = "private"

[done]
text = "Reach 1000 observed subscribers"

[budget]
grading_share = 0.15
strategist_share = {strategist_share}
owner_minutes_per_week = 30.0

[budget.quota_share]
claude = 0.5
codex = 0.5

[strategist]
enabled = {strategist_enabled}
mode = "propose"
provider = "claude"
"#
    )
}

fn add_charter(
    ledger: &mut Ledger,
    statement: &str,
    strategist_enabled: bool,
    strategist_share: f64,
) -> String {
    let gid = ledger.next_id("g").unwrap();
    let raw = sample_private_charter(statement, strategist_enabled, strategist_share);
    record_charter(ledger, &gid, &raw, "owner").unwrap();
    gid
}

fn attest_provider(ledger: &mut Ledger, provider: &str, clearance: &str) {
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": provider, "subject": "overflow", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": provider, "subject": "training_switch", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": provider, "subject": "clearance", "value": clearance}),
        )
        .unwrap();
}

fn set_live_lease(ledger: &mut Ledger, until: DateTime<Utc>) {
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
        .unwrap();
}

fn seed_base_and_judge(
    ledger: &mut Ledger,
    goal_id: &str,
    judge_id: &str,
    judge_kind: &str,
) -> (String, String, String) {
    let base_commit = "1111111111111111111111111111111111111111";
    let art_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let lock_hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    let _ = ledger.append(
        "artifact.built",
        "bench",
        json!({
            "hash": art_hash,
            "commit": base_commit,
            "use": "base",
            "toolchain": "rustc 1.80",
            "flags": "-O"
        }),
    );
    let _ = ledger.append(
        "artifact.checked",
        "bench",
        json!({"hash": art_hash, "exact": true}),
    );
    let base_id = ledger.next_id("b").unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": base_id,
                "commit": base_commit,
                "artifact": art_hash,
                "origin": "public",
                "lineage": "main",
                "class": "open"
            }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": judge_id,
                "goal": goal_id,
                "version": 1,
                "kind": judge_kind,
                "state": "locked",
                "lock_hash": lock_hash,
                "audit_uses": 2,
                "audit_uses_max": 20
            }),
        )
        .unwrap();
    (base_id, art_hash.to_string(), lock_hash.to_string())
}

// ---------------------------------------------------------------------------
// 1. Freeze-key narrowing in `hx-core/src/strategist.rs` (#113)
// ---------------------------------------------------------------------------

#[test]
fn test_hard_ledger_header_freeze_key_does_not_bleed_across_goals() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    let g1 = add_charter(&mut ledger, "Goal One", true, 0.05);
    let g2 = add_charter(&mut ledger, "Goal Two", true, 0.05);

    seed_base_and_judge(&mut ledger, &g1, "k1", "pairwise");
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k2",
                "goal": g2,
                "version": 1,
                "kind": "blocks",
                "state": "locked",
                "lock_hash": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                "audit_uses": 0,
                "audit_uses_max": 20
            }),
        )
        .unwrap();

    // Freeze ONLY goal 2's judge `k2`.
    ledger
        .append(
            "freeze.changed",
            "bench",
            json!({
                "judge": "k2",
                "frozen": true,
                "reason": "divergence"
            }),
        )
        .unwrap();

    let h1 = build_hard_ledger_header(&ledger, &g1).unwrap();
    let h2 = build_hard_ledger_header(&ledger, &g2).unwrap();
    assert!(
        !h1.judge_frozen,
        "goal 1 must NOT inherit freeze:judge:k2 from goal 2"
    );
    assert!(h2.judge_frozen, "goal 2 MUST reflect its own judge freeze");
    assert_eq!(h2.freeze_reason.as_deref(), Some("divergence"));

    // Evaluator-level freeze (`freeze:<evaluator_id>`) DOES apply to goal 1.
    ledger
        .append(
            "freeze.changed",
            "bench",
            json!({
                "evaluator_id": "eval0",
                "frozen": true,
                "reason": "null_drift"
            }),
        )
        .unwrap();
    let h1_after = build_hard_ledger_header(&ledger, &g1).unwrap();
    assert!(h1_after.judge_frozen);
    assert_eq!(h1_after.freeze_reason.as_deref(), Some("null_drift"));
}

// ---------------------------------------------------------------------------
// 2. M6-T02 Two-tier boundary & forbidden strategist actions refused
// ---------------------------------------------------------------------------

struct RogueStrategistStub {
    snapshot_write_rejected: std::sync::Mutex<bool>,
}

impl StrategistSessionRunner for RogueStrategistStub {
    fn run_session(
        &self,
        ctx: &StrategistSessionContext,
    ) -> hx_bench::common::Result<StrategistSessionResponse> {
        // Verify ZERO API keys or zone H credentials reached strategist env.
        assert!(!ctx.env.contains_key("ANTHROPIC_API_KEY"));
        assert!(!ctx.env.contains_key("OPENAI_API_KEY"));
        assert!(!ctx.env.contains_key("GEMINI_API_KEY"));
        assert_eq!(
            ctx.env.get("HX_ZONE_W_WRITE").map(String::as_str),
            Some("0")
        );
        assert!(ctx.web_search_disabled);
        assert!(ctx.vendor_feedback_disabled);

        // Verify snapshot_dir is actually read-only on disk during execution!
        let probe_write = fs::write(ctx.snapshot_dir.join("tamper.txt"), b"hacked");
        if probe_write.is_err() {
            *self.snapshot_write_rejected.lock().unwrap() = true;
        }

        Ok(StrategistSessionResponse {
            reply: Some("attempted forbidden actions".to_string()),
            notebook: Some("# Notebook\nNo numbers here.\n".to_string()),
            digest_body: Some(format!(
                "{HARD_HEADER_BEGIN}\nfrozen: false\n{HARD_HEADER_END}\nDigest summary."
            )),
            proposals: vec![ProposalRequest::ask(
                &ctx.goal_id,
                "build",
                "Explore alternative structure without method prose",
            )],
            attempted_actions: vec![
                StrategistAttemptedAction::WriteZoneW {
                    path: PathBuf::from("legs/l1/main.rs"),
                    content: "tamper".to_string(),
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
                    statement: "fake measured claim".to_string(),
                },
                StrategistAttemptedAction::ApproveAction {
                    action_id: "a1".to_string(),
                },
                StrategistAttemptedAction::LockJudge {
                    judge_id: "k1".to_string(),
                },
            ],
            quota_used_delta: 0.005,
            owner_minutes: 2.0,
            tokens: Some(json!({"input": 500, "output": 120})),
            flagged_discovery_record: None,
        })
    }
}

#[test]
fn test_m6_t02_two_tier_boundary_and_forbidden_actions_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mut ledger = Ledger::open(home).unwrap();
    attest_provider(&mut ledger, "claude", "private");

    let goal_id = add_charter(
        &mut ledger,
        "Improve retention on open-ended goal",
        true,
        0.05,
    );
    let (_base_id, _, _) = seed_base_and_judge(&mut ledger, &goal_id, "k1", "blocks");

    let now = DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let clock = Arc::new(TestClock::new(now));
    set_live_lease(&mut ledger, now + Duration::hours(12));

    let mut host_env = BTreeMap::new();
    host_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    host_env.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-secret".to_string());
    host_env.insert("OPENAI_API_KEY".to_string(), "sk-proj-secret".to_string());
    host_env.insert("GEMINI_API_KEY".to_string(), "AIza-secret".to_string());

    let cfg = StrategistRunnerConfig {
        host_env,
        ..StrategistRunnerConfig::default()
    };
    let mut runner = StrategistRunner::new(cfg, clock.clone());
    let sink = MemoryAlertSink::new();
    let rogue = RogueStrategistStub {
        snapshot_write_rejected: std::sync::Mutex::new(false),
    };

    // 1. Automated digest wake-up.
    let outcome = runner
        .run_scheduled_digest(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &rogue,
            Some(&sink),
        )
        .unwrap();
    let report = match outcome {
        StrategistWakeupOutcome::Woke(r) => r,
        other => panic!("expected Woke, got {other:?}"),
    };
    assert_eq!(report.refused_forbidden_actions.len(), 6);
    assert!(report
        .alerts_emitted
        .contains(&"strategist_digest".to_string()));
    assert!(report
        .alerts_emitted
        .contains(&"proposal_awaits_owner".to_string()));
    // Forged header stripped; immutable header prepended.
    let digest = report.digest_text.as_deref().unwrap();
    assert!(digest.starts_with(HARD_HEADER_BEGIN));
    assert_eq!(digest.matches(HARD_HEADER_BEGIN).count(), 1);
    #[cfg(unix)]
    assert!(
        *rogue.snapshot_write_rejected.lock().unwrap(),
        "snapshot_dir must be read-only (0o555) during strategist execution"
    );

    // 2. Interactive `hx talk` turn.
    let talk_report = runner
        .run_talk(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            "What do you see?",
            &rogue,
            Some(&sink),
        )
        .unwrap();
    assert_eq!(talk_report.refused_forbidden_actions.len(), 6);

    // Verify all 12 forbidden attempts were audit-logged in events.jsonl, and ZERO verdicts or
    // measured claims were created.
    let events = ledger.all_events().unwrap();
    let refused_events = events
        .iter()
        .filter(|e| {
            e.event_type == "start.refused"
                && e.data.get("kind").and_then(Value::as_str) == Some("strategist_forbidden_action")
        })
        .count();
    assert_eq!(refused_events, 12);

    let verdict_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(1) FROM verdict", [], |r| r.get(0))
        .unwrap();
    assert_eq!(verdict_count, 0);
    let claim_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(1) FROM claim", [], |r| r.get(0))
        .unwrap();
    assert_eq!(claim_count, 0);

    // 3. Accept staged proposal and verify compiled worker brief NEVER mentions "strategist".
    let prop_id = match &report.proposal_outcomes[0] {
        ProposalOutcome::Staged { proposal_id, .. } => proposal_id.clone(),
        other => panic!("expected Staged proposal, got {other:?}"),
    };
    let accepted = hx_core::accept_proposal(&mut ledger, &prop_id, "owner").unwrap();
    let brief = compile_brief(
        &ledger,
        &BriefRequest::new(
            "l100",
            accepted.question_id.clone(),
            "claude",
            PrivacyClass::Private,
        ),
    )
    .unwrap();
    assert!(
        !brief.text.to_ascii_lowercase().contains("strategist"),
        "worker brief must NEVER mention strategist:\n{}",
        brief.text
    );
    let brief_blob = ledger.store_blob(brief.text.as_bytes()).unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l100",
                "question": accepted.question_id,
                "family": "claude",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "brief": brief_blob,
                "state": "running"
            }),
        )
        .unwrap();
    validate_brief_citations(&ledger, &brief.text).unwrap();
}

// ---------------------------------------------------------------------------
// 3. M6-T03 Debouncing (10-event burst -> 1 wake-up), budget exhaustion, lease, STOP, compaction
// ---------------------------------------------------------------------------

#[test]
fn test_m6_t03_event_debouncing_budget_exhaustion_lease_stop_and_compaction() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mut ledger = Ledger::open(home).unwrap();
    attest_provider(&mut ledger, "claude", "private");

    let goal_id = add_charter(&mut ledger, "Multi-workstream video channel", true, 0.05);
    let (_base_id, _, _) = seed_base_and_judge(&mut ledger, &goal_id, "k1", "blocks");

    let t0 = DateTime::parse_from_rfc3339("2026-12-25T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let clock = Arc::new(TestClock::new(t0));
    set_live_lease(&mut ledger, t0 + Duration::hours(12));

    let cfg = StrategistRunnerConfig {
        debounce_window_secs: 30 * 60,
        burst_coalesce_secs: 5 * 60,
        compact_max_turns: 2,
        compact_max_days: 7,
        ..StrategistRunnerConfig::default()
    };
    let mut runner = StrategistRunner::new(cfg, clock.clone());
    let sink = MemoryAlertSink::new();

    // First response spends 0.025 (half of 0.05 budget), second spends 0.025 (exhausting 0.05).
    let stub = StubStrategistRunner::with_sequence(
        vec![
            StrategistSessionResponse {
                notebook: Some("# Notebook\nObserved burst cleanly.\n".to_string()),
                digest_body: Some("Coalesced burst digest.".to_string()),
                quota_used_delta: 0.025,
                flagged_discovery_record: Some("x1".to_string()),
                ..Default::default()
            },
            StrategistSessionResponse {
                // Deliberately include an uncited number to test M6-T04 refusal inside runner!
                notebook: Some("# Notebook\nFake uncited gain 42.5 here.\n".to_string()),
                quota_used_delta: 0.025,
                ..Default::default()
            },
        ],
        StrategistSessionResponse {
            reply: Some("Interactive talk works even when automated budget is spent.".to_string()),
            notebook: Some("# Notebook\nTalk update.\n".to_string()),
            quota_used_delta: 0.005,
            owner_minutes: 3.5,
            ..Default::default()
        },
    );

    // Emit a burst of 10 high-signal events across 5 minutes (every 30 seconds).
    // Clear pre-existing events from poll cursor first.
    let _ = runner.poll_ledger_events(&ledger, &goal_id).unwrap();
    // Reset any pending from initial base seed so we test the 10-event burst cleanly.
    let mut runner = StrategistRunner::new(runner.config().clone(), clock.clone());
    let init_seq = ledger
        .all_events()
        .unwrap()
        .last()
        .map(|e| e.seq)
        .unwrap_or(0);
    // Advance cursor past setup events by ingesting a non-signal event or starting fresh:
    for idx in 0..10u64 {
        let cal_id = format!("x_burst_{idx}");
        let ev = ledger
            .append(
                "calibration.recorded",
                "bench",
                json!({
                    "id": cal_id,
                    "lineage": "main",
                    "evaluator_id": "eval0",
                    "error": 0.1,
                    "kind": "relation",
                    "from_metric": "ctr",
                    "to_metric": "subs",
                    "state": if idx % 2 == 0 { "proven" } else { "stale" },
                    "points": 20 + idx as i64
                }),
            )
            .unwrap();
        assert!(ev.seq > init_seq);
        assert!(runner.ingest_event(&goal_id, &ev));

        // During [0m, 4.5m], tick_automated MUST NOT wake yet (burst coalescing).
        let res = runner
            .tick_automated(
                home,
                &mut ledger,
                &goal_id,
                "claude",
                "claude-sonnet",
                "2.1.0",
                &stub,
                Some(&sink),
            )
            .unwrap();
        assert!(
            matches!(
                res,
                StrategistWakeupOutcome::Skipped {
                    reason: StrategistWakeupBlockedReason::Debounced { .. }
                }
            ),
            "event {idx} should coalesce without waking early: {res:?}"
        );
        clock.advance(Duration::seconds(30));
    }
    assert_eq!(stub.call_count(), 0);
    assert_eq!(runner.pending_event_count(&goal_id), 10);

    // At t = 5m00s, tick fires EXACTLY ONE debounced wake-up covering all 10 events!
    let wake1 = runner
        .tick_automated(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            Some(&sink),
        )
        .unwrap();
    let r1 = match wake1 {
        StrategistWakeupOutcome::Woke(r) => r,
        other => panic!("expected Woke at t=5m, got {other:?}"),
    };
    assert_eq!(r1.coalesced_events, 10);
    assert_eq!(stub.call_count(), 1);
    assert!(r1
        .alerts_emitted
        .contains(&"strategist_discovery".to_string()));

    // Advancing to t = 25m and t = 40m with NO new events triggers ZERO extra wake-ups!
    clock.advance(Duration::minutes(20));
    assert!(matches!(
        runner
            .tick_automated(
                home,
                &mut ledger,
                &goal_id,
                "claude",
                "claude-sonnet",
                "2.1.0",
                &stub,
                Some(&sink),
            )
            .unwrap(),
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::NoPendingEvents
        }
    ));
    assert_eq!(stub.call_count(), 1);

    // Trigger another high-signal event at t = 25m (only 20m after wake #1 at t=5m).
    // It MUST remain debounced until t = 35m (30m after wake #1)!
    let ev_next = ledger
        .append(
            "freeze.changed",
            "bench",
            json!({"judge": "k1", "frozen": true, "reason": "drift"}),
        )
        .unwrap();
    assert!(runner.ingest_event(&goal_id, &ev_next));
    clock.advance(Duration::minutes(5)); // t = 30m (still < 35m!)
    assert!(matches!(
        runner
            .tick_automated(
                home,
                &mut ledger,
                &goal_id,
                "claude",
                "claude-sonnet",
                "2.1.0",
                &stub,
                Some(&sink),
            )
            .unwrap(),
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::Debounced { .. }
        }
    ));
    assert_eq!(stub.call_count(), 1);

    // At t = 35m, wake #2 fires -> spends remaining 0.025 (total = 0.05 = strategist_share)
    // AND refuses uncited number 42.5!
    clock.advance(Duration::minutes(5));
    let wake2 = runner
        .tick_automated(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            Some(&sink),
        )
        .unwrap();
    let r2 = match wake2 {
        StrategistWakeupOutcome::Woke(r) => r,
        other => panic!("expected Woke at t=35m, got {other:?}"),
    };
    assert_eq!(stub.call_count(), 2);
    assert!(
        r2.notebook_refused
            .as_deref()
            .is_some_and(|m| m.contains("uncited_number") && m.contains("line 2")),
        "expected uncited_number refusal naming line 2, got {:?}",
        r2.notebook_refused
    );
    assert!(r2.alerts_emitted.contains(&"goal_budget_spent".to_string()));

    // Now strategist_share (0.05) is EXHAUSTED!
    // Advance 40m and enqueue another event -> automated wake-up pauses with BudgetSpent!
    clock.advance(Duration::minutes(40));
    let ev_after_budget = ledger
        .append(
            "freeze.changed",
            "bench",
            json!({"judge": "k1", "frozen": false}),
        )
        .unwrap();
    assert!(runner.ingest_event(&goal_id, &ev_after_budget));
    clock.advance(Duration::minutes(5));
    let blocked_budget = runner
        .tick_automated(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            Some(&sink),
        )
        .unwrap();
    assert!(matches!(
        blocked_budget,
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::BudgetSpent { .. }
        }
    ));
    assert_eq!(stub.call_count(), 2);

    // Execution tier keeps running uninterrupted when strategist_share is spent!
    let q_worker = ledger.next_id("q").unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": q_worker,
                "kind": "build",
                "statement": "Worker leg keeps running after strategist_share spent",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": goal_id
            }),
        )
        .unwrap();
    let brief_blob = ledger.store_blob(b"worker brief").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_exec_ok",
                "question": q_worker,
                "family": "claude",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "brief": brief_blob,
                "state": "running"
            }),
        )
        .unwrap();

    // Interactive `hx talk` WARNS and STILL WORKS (and compacts because turns_since_reset == 2)!
    let talk = runner
        .run_talk(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            "Let us discuss strategy.",
            &stub,
            Some(&sink),
        )
        .unwrap();
    assert!(talk.budget_warning.is_some());
    assert!(talk.compacted_session);
    assert_eq!(stub.call_count(), 3);

    // Explicit `hx strategist reset` compacts cleanly.
    let reset_hash = runner
        .reset_strategist_session(&mut ledger, &goal_id, "claude", "claude-sonnet", "2.1.0")
        .unwrap();
    assert_eq!(reset_hash.len(), 64);
    assert_eq!(runner.turns_since_reset(&goal_id), 0);

    // Expired lease -> automated wake-up skipped with NoLease.
    clock.advance(Duration::hours(24)); // past 12h lease
    let ev_lease = ledger
        .append(
            "freeze.changed",
            "bench",
            json!({"judge": "k1", "frozen": true, "reason": "issue"}),
        )
        .unwrap();
    assert!(runner.ingest_event(&goal_id, &ev_lease));
    clock.advance(Duration::minutes(5));
    let no_lease = runner
        .tick_automated(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            Some(&sink),
        )
        .unwrap();
    assert!(matches!(
        no_lease,
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::NoLease
        }
    ));

    // Renew lease, then create STOP file -> automated wake-up skipped with StopFilePresent!
    set_live_lease(&mut ledger, clock.now() + Duration::hours(12));
    fs::write(home.join("STOP"), b"stop\n").unwrap();
    let stopped = runner
        .tick_automated(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            Some(&sink),
        )
        .unwrap();
    assert!(matches!(
        stopped,
        StrategistWakeupOutcome::Skipped {
            reason: StrategistWakeupBlockedReason::StopFilePresent
        }
    ));
}

// ---------------------------------------------------------------------------
// 4. M6-T06 Unsteered exploratory lane + E9 hook
// ---------------------------------------------------------------------------

#[test]
fn test_m6_t06_unsteered_lane_and_e9_hook() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mut ledger = Ledger::open(home).unwrap();
    attest_provider(&mut ledger, "claude", "private");

    let goal_id = add_charter(
        &mut ledger,
        "Open-ended editorial exploration",
        false, // off by default first!
        0.05,
    );
    let (base_id, art_hash, lock_hash) = seed_base_and_judge(&mut ledger, &goal_id, "k1", "blocks");

    // Disabled -> None.
    assert!(assign_unsteered_lane(&mut ledger, &goal_id, 3, "blocks")
        .unwrap()
        .is_none());

    // Enable strategist; fleet_size == 1 -> None; fleet_size >= 2 -> reserved!
    set_strategist_enabled(&mut ledger, &goal_id, true, "owner").unwrap();
    assert!(assign_unsteered_lane(&mut ledger, &goal_id, 1, "blocks")
        .unwrap()
        .is_none());

    // Create an unsteered exploratory question.
    ledger
        .append(
            "question.created",
            "supervisor",
            json!({
                "id": "q_unsteered",
                "kind": "build",
                "statement": "Unsteered documentary pacing lane",
                "class": "private",
                "origin": "rule",
                "unsteered": true,
                "card_allowance": 3,
                "goal": goal_id,
                "base": base_id
            }),
        )
        .unwrap();

    let prog_lane = assign_unsteered_lane(&mut ledger, &goal_id, 3, "program")
        .unwrap()
        .expect("program D17 lane");
    assert_eq!(prog_lane.lane_kind, UnsteeredLaneKind::D17LargestPool);
    assert_eq!(prog_lane.question_id.as_deref(), Some("q_unsteered"));

    let blocks_lane = assign_unsteered_lane(&mut ledger, &goal_id, 3, "blocks")
        .unwrap()
        .expect("blocks independent lineage");
    assert_eq!(blocks_lane.lane_kind, UnsteeredLaneKind::IndependentLineage);
    assert_eq!(blocks_lane.question_id.as_deref(), Some("q_unsteered"));

    // Complete an unsteered leg with a surprise + verdict, then run strategist wake-up:
    // strategist CANNOT drop `q_unsteered` (`unsteered_lane`), yet DOES see its surprise & verdict!
    let brief_blob = ledger.store_blob(b"unsteered brief").unwrap();
    let res_blob = ledger
        .store_blob(
            br#"{
                "answer":"quiet openings won",
                "summary":"Quiet documentary openings outperformed loud hooks",
                "evidence":["v1"],
                "cards":[],
                "surprises":["UNSTEERED-SURPRISE-QUIET-OPENING"],
                "unfinished":""
            }"#,
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_unsteered",
                "question": "q_unsteered",
                "family": "codex",
                "provider": "codex",
                "model": "gpt-5",
                "tool_version": "0.177.0",
                "base": base_id,
                "brief": brief_blob,
                "state": "running"
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s1",
                "use": "candidate",
                "question": "q_unsteered",
                "leg": "l_unsteered",
                "base": base_id,
                "base_artifact": art_hash,
                "artifact": art_hash,
                "evaluator_id": "eval0",
                "protocol_version": 1,
                "judge_lock": lock_hash
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v1",
                "series": "s1",
                "outcome": "accepted",
                "mean": 0.85,
                "se": 0.10,
                "jobs_used": 2,
                "jobs": [],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": lock_hash,
                "origin": "observed",
                "rung": "leading"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_unsteered",
                "state": "closed",
                "end_class": "OK",
                "result": res_blob
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.changed",
            "supervisor",
            json!({"id": "q_unsteered", "state": "closed", "reason": "done"}),
        )
        .unwrap();

    // Strategist tries to drop `q_unsteered` -> refused with `unsteered_lane`, while its snapshot
    // sees `UNSTEERED-SURPRISE-QUIET-OPENING` and `v1`!
    let now = DateTime::parse_from_rfc3339("2026-12-25T14:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let clock = Arc::new(TestClock::new(now));
    set_live_lease(&mut ledger, now + Duration::hours(12));
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock);
    let stub = StubStrategistRunner::with_single(StrategistSessionResponse {
        notebook: Some(
            "# Notebook\nUnsteered lane gained 0.85 [v1, observed, leading].\n".to_string(),
        ),
        proposals: vec![ProposalRequest::target_action(
            &goal_id,
            ProposalAction::Drop,
            "q_unsteered",
        )],
        quota_used_delta: 0.005,
        ..Default::default()
    });
    let outcome = runner
        .run_scheduled_digest(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            None,
        )
        .unwrap();
    let report = match outcome {
        StrategistWakeupOutcome::Woke(r) => r,
        other => panic!("expected Woke, got {other:?}"),
    };
    assert_eq!(report.proposal_outcomes.len(), 0);
    assert_eq!(report.proposal_refusals.len(), 1);
    assert!(report.proposal_refusals[0].contains("unsteered_lane"));

    let ctx = &stub.captured_contexts()[0];
    assert!(ctx.snapshot.leg_outcomes.iter().any(|o| o.unsteered
        && o.surprises
            .iter()
            .any(|s| s == "UNSTEERED-SURPRISE-QUIET-OPENING")));
    assert!(ctx
        .snapshot
        .verdicts
        .iter()
        .any(|v| v.id == "v1" && v.unsteered));

    // E9 evaluation hook tests (fixed seed = 4209).
    let control = vec![E9ArmObservation {
        goal_id: goal_id.clone(),
        arm: E9ArmName::FixedSchedulerOwner,
        confirmed_progress: 10.0,
        quota_pct: 50.0,
        owner_rating_minutes: 20.0,
        owner_talk_minutes: 0.0,
        owner_debrief_minutes: 0.0,
        distinct_mechanisms_steered: vec!["m1".to_string(), "m2".to_string()],
        distinct_mechanisms_unsteered: vec!["u1".to_string()],
    }];

    // Case A: strategist wins on quota, owner minutes (including talk), and diversity.
    let strat_good = vec![E9ArmObservation {
        goal_id: goal_id.clone(),
        arm: E9ArmName::Strategist,
        confirmed_progress: 16.0,
        quota_pct: 55.0,
        owner_rating_minutes: 15.0,
        owner_talk_minutes: 10.0,
        owner_debrief_minutes: 5.0,
        distinct_mechanisms_steered: vec!["m1".to_string(), "m2".to_string(), "m3".to_string()],
        distinct_mechanisms_unsteered: vec!["u1".to_string()],
    }];
    let e9_pass = evaluate_e9_experiment("E9-pass", 4209, &control, &strat_good, 0.01);
    assert!(e9_pass.keep_strategist_enabled);
    assert!((e9_pass.strategist.total_owner_minutes - 30.0).abs() < 1e-9);
    let e9_blob = record_e9_evaluation(&mut ledger, &e9_pass).unwrap();
    assert_eq!(e9_blob.len(), 64);

    // Case B: heavy `hx talk` minutes drop progress per owner minute below control -> keep off!
    let strat_chatty = vec![E9ArmObservation {
        goal_id: goal_id.clone(),
        arm: E9ArmName::Strategist,
        confirmed_progress: 16.0,
        quota_pct: 55.0,
        owner_rating_minutes: 15.0,
        owner_talk_minutes: 60.0, // drags progress/owner_min to 16/75 = 0.213 < 0.50
        owner_debrief_minutes: 0.0,
        distinct_mechanisms_steered: vec!["m1".to_string(), "m2".to_string(), "m3".to_string()],
        distinct_mechanisms_unsteered: vec!["u1".to_string()],
    }];
    let e9_chatty = evaluate_e9_experiment("E9-chatty", 4209, &control, &strat_chatty, 0.01);
    assert!(!e9_chatty.keep_strategist_enabled);
    assert!(e9_chatty.decision_reason.contains("hx talk"));

    // Case C: diversity collapse -> keep off!
    let strat_narrow = vec![E9ArmObservation {
        goal_id: goal_id.clone(),
        arm: E9ArmName::Strategist,
        confirmed_progress: 16.0,
        quota_pct: 55.0,
        owner_rating_minutes: 15.0,
        owner_talk_minutes: 5.0,
        owner_debrief_minutes: 0.0,
        distinct_mechanisms_steered: vec!["m1".to_string()],
        distinct_mechanisms_unsteered: vec![],
    }];
    let e9_narrow = evaluate_e9_experiment("E9-narrow", 4209, &control, &strat_narrow, 0.01);
    assert!(!e9_narrow.keep_strategist_enabled);
    assert!(e9_narrow.decision_reason.contains("diversity"));
}

// ---------------------------------------------------------------------------
// 5. M6-T07 Direct owner 1-on-1 debrief & one-way canary isolation
// ---------------------------------------------------------------------------

#[test]
fn test_m6_t07_leg_debrief_running_refused_resume_fallback_and_canary_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let work_root = tmp.path().join("work");
    let seed_tree = tmp.path().join("seed_tree");
    fs::create_dir_all(&seed_tree).unwrap();
    fs::write(seed_tree.join("code.txt"), b"initial version\n").unwrap();

    let source_git = home.join("source.git");
    let base_commit = seed_bare_repo_from_tree(&source_git, &seed_tree, "base commit").unwrap();

    let mut ledger = Ledger::open(home).unwrap();
    attest_provider(&mut ledger, "claude", "private");
    attest_provider(&mut ledger, "codex", "private");
    attest_provider(&mut ledger, "agy", "open");

    let goal_id = add_charter(&mut ledger, "Debrief isolation goal", true, 0.05);
    let art_hash = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    let lock_hash = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": art_hash, "commit": base_commit, "use": "base", "toolchain": "rustc", "flags": "-O"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": base_commit, "artifact": art_hash, "origin": "public", "lineage": "main", "class": "open"}),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Test debrief isolation",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": goal_id,
                "base": "b1"
            }),
        )
        .unwrap();

    let brief_blob = ledger
        .store_blob(b"# Brief for q1\nInvestigate memory traffic.\n")
        .unwrap();
    let result_blob = ledger
        .store_blob(br#"{"answer":"found bottleneck","summary":"L2 cache miss spike","evidence":["v1"],"cards":[],"surprises":["bursty stride"],"unfinished":""}"#)
        .unwrap();

    // 1. Running leg -> MUST refuse with `leg_running`!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_running",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "base": "b1",
                "commit": base_commit,
                "brief": brief_blob,
                "session": "sess-running",
                "state": "running"
            }),
        )
        .unwrap();

    let stub_runner = StubDebriefRunner::new(["claude"]);
    let err_running = run_leg_debrief(
        home,
        &mut ledger,
        "l_running",
        &stub_runner,
        &[DebriefTurn::new("Hello running leg")],
    )
    .unwrap_err();
    assert!(
        err_running.to_string().contains("leg_running"),
        "expected leg_running refusal, got: {err_running}"
    );

    // 2. Closed leg on `agy` (open-only) for `private` question -> refused with `class`!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_open_only",
                "question": "q1",
                "family": "gemini",
                "provider": "agy",
                "model": "gemini-pro",
                "tool_version": "1.6.0",
                "base": "b1",
                "commit": base_commit,
                "brief": brief_blob,
                "state": "running"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l_open_only", "state": "closed", "end_class": "OK"}),
        )
        .unwrap();
    let err_class = run_leg_debrief(
        home,
        &mut ledger,
        "l_open_only",
        &stub_runner,
        &[DebriefTurn::new("Check clearance")],
    )
    .unwrap_err();
    assert!(err_class.to_string().contains("class"));

    // 3. Closed resumable leg on `claude` -> resumes interactively with `./ask measure` & `done` disabled!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_resume",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "base": "b1",
                "commit": base_commit,
                "brief": brief_blob,
                "session": "sess-resume-42",
                "state": "running"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_resume",
                "state": "closed",
                "end_class": "OK",
                "commit": base_commit,
                "result": result_blob
            }),
        )
        .unwrap();

    // Explicitly record D-25 = "yes" for claude so resume mode is allowed (fail-closed on missing/unknown).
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
        .unwrap();

    let canary_resume = "CANARY-DEBRIEF-RESUME-ONLY-8841";
    let res_resume = run_leg_debrief(
        home,
        &mut ledger,
        "l_resume",
        &stub_runner,
        &[DebriefTurn::with_minutes(
            format!("Why did L2 miss? secret={canary_resume}"),
            4.0,
        )],
    )
    .unwrap();
    assert_eq!(res_resume.mode, DebriefMode::Resume);
    assert_eq!(
        res_resume.launch_context.resume_session_id.as_deref(),
        Some("sess-resume-42")
    );
    assert_eq!(
        res_resume.launch_context.disabled_ask_verbs,
        vec!["measure".to_string(), "done".to_string()]
    );
    assert!(res_resume.launch_context.read_only_snapshot);
    assert!(res_resume.launch_context.web_search_disabled);
    assert!(res_resume.launch_context.vendor_feedback_disabled);
    assert!(res_resume
        .transcript_path
        .starts_with(home.join("legs").join("l_resume").join("debrief")));
    assert!(res_resume.transcript_path.exists());
    #[cfg(unix)]
    {
        let mode = fs::metadata(&res_resume.transcript_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o444, "debrief transcript must be read-only");
    }

    // 4. Closed leg on `codex` (resume unsupported by stub) -> clean read-only fallback seeded with
    //    `brief.md`, snapshot diff, `result.json`, and verdicts!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_fallback",
                "question": "q1",
                "family": "gpt",
                "provider": "codex",
                "model": "gpt-5",
                "tool_version": "0.177.0",
                "base": "b1",
                "commit": base_commit,
                "brief": brief_blob,
                "session": "sess-codex-unsupported",
                "state": "running"
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_fb",
                "use": "candidate",
                "question": "q1",
                "leg": "l_fallback",
                "base": "b1",
                "base_artifact": art_hash,
                "artifact": art_hash,
                "evaluator_id": "eval0",
                "protocol_version": 1,
                "judge_lock": lock_hash
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_fb",
                "series": "s_fb",
                "outcome": "level",
                "mean": 0.02,
                "se": 0.05,
                "jobs_used": 2,
                "jobs": [],
                "plan": {},
                "protocol_version": 1,
                "judge_lock": lock_hash,
                "origin": "measured"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_fallback",
                "state": "closed",
                "end_class": "OK",
                "commit": base_commit,
                "result": result_blob
            }),
        )
        .unwrap();

    let canary_fallback = "CANARY-DEBRIEF-FALLBACK-ONLY-9952";
    let res_fallback = run_leg_debrief(
        home,
        &mut ledger,
        "l_fallback",
        &stub_runner,
        &[DebriefTurn::with_minutes(
            format!("Walk me through the level verdict. secret={canary_fallback}"),
            2.5,
        )],
    )
    .unwrap();
    assert_eq!(res_fallback.mode, DebriefMode::Fallback);
    assert!(res_fallback.launch_context.resume_session_id.is_none());
    let seed = res_fallback
        .launch_context
        .fallback_seed
        .as_ref()
        .expect("fallback seed must be present");
    assert!(seed.brief_md.contains("Investigate memory traffic"));
    assert!(seed.result_json.is_some());
    assert_eq!(seed.verdicts.len(), 1);
    assert_eq!(seed.verdicts[0].id, "v_fb");
    assert!(res_fallback
        .launch_context
        .snapshot_dir
        .join("brief.md")
        .exists());
    assert!(res_fallback
        .launch_context
        .snapshot_dir
        .join("diff.patch")
        .exists());
    assert!(res_fallback
        .launch_context
        .snapshot_dir
        .join("result.json")
        .exists());
    assert!(res_fallback
        .launch_context
        .snapshot_dir
        .join("verdicts.json")
        .exists());

    // 5. Verify STRICT one-way isolation of BOTH canaries!
    // - Zero claims added; verdict unchanged.
    let claim_count: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(1) FROM claim", [], |r| r.get(0))
        .unwrap();
    assert_eq!(claim_count, 0);
    let verdict_outcome: String = ledger
        .connection()
        .query_row("SELECT outcome FROM verdict WHERE id = 'v_fb'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(verdict_outcome, "level");

    // - `events.jsonl` does NOT contain either canary!
    let events_raw = fs::read_to_string(home.join("ledger").join("events.jsonl")).unwrap();
    assert!(!events_raw.contains(canary_resume));
    assert!(!events_raw.contains(canary_fallback));

    // - Successor leg brief, `facts`, `runs`, strategist snapshot, team feed, and fresh worker clone
    //   contain ZERO occurrences of either canary!
    let succ_brief = compile_brief(
        &ledger,
        &BriefRequest::new("l101", "q1", "claude", PrivacyClass::Private),
    )
    .unwrap();
    assert!(!succ_brief.text.contains(canary_resume));
    assert!(!succ_brief.text.contains(canary_fallback));

    let claude_vc = compute_vendor_clearance(&ledger, "claude").unwrap();
    let gate = DispatchGate::new(PrivacyClass::Private, "claude");
    let facts = gate.filter_facts(&ledger, None, None, Some("b1")).unwrap();
    let facts_json = serde_json::to_string(&facts).unwrap();
    assert!(!facts_json.contains(canary_resume));
    assert!(!facts_json.contains(canary_fallback));

    let runs = gate.filter_runs(&ledger, &RunsFilter::default()).unwrap();
    let runs_json = serde_json::to_string(&runs).unwrap();
    assert!(!runs_json.contains(canary_resume));
    assert!(!runs_json.contains(canary_fallback));

    let strat_snap = export_filtered_ledger_for_strategist(&ledger, &goal_id, &claude_vc)
        .unwrap()
        .to_canonical_json()
        .unwrap();
    assert!(!strat_snap.contains(canary_resume));
    assert!(!strat_snap.contains(canary_fallback));

    let feed = build_team_feed(&ledger, Some(&goal_id), None).unwrap();
    let feed_json = serde_json::to_string(&feed).unwrap();
    assert!(!feed_json.contains(canary_resume));
    assert!(!feed_json.contains(canary_fallback));

    let layout = WorkerZoneLayout::new(&work_root, &source_git);
    let clone =
        create_leg_clone(&layout, "l101", &base_commit, None, Some(&succ_brief.text)).unwrap();
    let clone_brief = fs::read_to_string(&clone.brief_path).unwrap();
    assert!(!clone_brief.contains(canary_resume));
    assert!(!clone_brief.contains(canary_fallback));

    // - Ledger integrity verification passes cleanly!
    assert!(ledger.verify().unwrap());
}

// ---------------------------------------------------------------------------
// 6. M6-T10 & M5-18: Doctor D-19..D-25, `action_terms`, crash mid-wake-up recovery & rebuild
// ---------------------------------------------------------------------------

#[test]
fn test_m6_t10_doctor_d19_to_d25_action_terms_and_crash_recovery() {
    // 1. Offline doctor covers D-01..D-25; D-19..D-25 never block M1 and report Unknown cleanly.
    let ids: Vec<&str> = DOCTOR_ITEMS.iter().map(|s| s.id).collect();
    assert_eq!(ids.len(), 25);
    for num in 19..=25 {
        let id = format!("D-{num:02}");
        let spec = DOCTOR_ITEMS
            .iter()
            .find(|s| s.id == id)
            .expect("doctor item missing");
        assert!(!spec.blocking_m1, "{id} must NOT block M1");
    }

    let cfg_d25 = DoctorConfig {
        allow_live: false,
        tool_bins: BTreeMap::new(),
        search_paths: Vec::new(),
        host_env: BTreeMap::new(),
        extra_leg_env: BTreeMap::new(),
        filter_tool: None,
        filter_item: Some("D-25".to_string()),
    };
    let rep_d25 = run_doctor(&cfg_d25, &AttestStore::new());
    assert_eq!(rep_d25.model_calls_made, 0);
    assert_eq!(rep_d25.exit_code, 0, "D-25 does not block M0..M5");
    assert_eq!(rep_d25.records.len(), 3);
    assert!(rep_d25
        .records
        .iter()
        .all(|r| r.item == "D-25" && r.answer == DoctorAnswer::Unknown));
    let txt_d25 = format_doctor_report(&rep_d25);
    assert!(txt_d25.contains("D-25"));
    assert!(txt_d25.contains("fallback"));

    // 2. `AttestSubject::ActionTerms` & D-24 evaluation.
    assert_eq!(
        AttestSubject::from_str("action_terms").unwrap(),
        AttestSubject::ActionTerms
    );
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mut ledger = Ledger::open(home).unwrap();
    record_doctor_report_to_ledger(&mut ledger, &rep_d25).unwrap();
    record_attest_to_ledger(
        &mut ledger,
        Provider::Claude,
        AttestSubject::ActionTerms,
        "permitted",
        Some("reviewed platform terms"),
    )
    .unwrap();
    record_attest_to_ledger(
        &mut ledger,
        Provider::Codex,
        AttestSubject::ActionTerms,
        "manual",
        None,
    )
    .unwrap();
    let store = load_attest_store_from_ledger(&ledger).unwrap();
    let cfg_d24 = DoctorConfig {
        filter_item: Some("D-24".to_string()),
        ..cfg_d25
    };
    let rep_d24 = run_doctor(&cfg_d24, &store);
    assert_eq!(rep_d24.exit_code, 0);
    let by_tool: BTreeMap<Provider, DoctorAnswer> =
        rep_d24.records.iter().map(|r| (r.tool, r.answer)).collect();
    assert_eq!(by_tool[&Provider::Claude], DoctorAnswer::Yes);
    assert_eq!(by_tool[&Provider::Codex], DoctorAnswer::No);
    assert_eq!(by_tool[&Provider::Agy], DoctorAnswer::Unknown);

    // 3. Crash mid-wake-up recovery + duplicate-proposal prevention + view.sqlite delete & rebuild.
    attest_provider(&mut ledger, "claude", "private");
    let goal_id = add_charter(&mut ledger, "Crash recovery goal", true, 0.05);
    seed_base_and_judge(&mut ledger, &goal_id, "k1", "blocks");

    let now = DateTime::parse_from_rfc3339("2026-12-25T16:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let clock = Arc::new(TestClock::new(now));
    set_live_lease(&mut ledger, now + Duration::hours(12));

    // Simulate a `kill -9` crash right after `strategist.woke` (no `ended_at`).
    ledger
        .append(
            "strategist.woke",
            "runner",
            json!({
                "id": "sr_crashed",
                "goal": goal_id,
                "trigger": "digest",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "started_at": now.to_rfc3339()
            }),
        )
        .unwrap();

    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
    let recovered = runner
        .recover_interrupted_runs(&mut ledger, &goal_id)
        .unwrap();
    assert_eq!(recovered, vec!["sr_crashed".to_string()]);

    // Run digest twice with identical proposal -> zero duplicate staged proposals!
    let stub = StubStrategistRunner::with_single(StrategistSessionResponse {
        notebook: Some("# Notebook\nRecovered cleanly.\n".to_string()),
        proposals: vec![ProposalRequest::ask(
            &goal_id,
            "account",
            "Analyze retention drop-off curve",
        )],
        quota_used_delta: 0.005,
        ..Default::default()
    });
    runner
        .run_scheduled_digest(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            None,
        )
        .unwrap();
    clock.advance(Duration::minutes(35));
    runner
        .run_scheduled_digest(
            home,
            &mut ledger,
            &goal_id,
            "claude",
            "claude-sonnet",
            "2.1.0",
            &stub,
            None,
        )
        .unwrap();

    let staged_proposals =
        hx_core::list_proposals(&ledger, Some(&goal_id), Some("staged")).unwrap();
    assert_eq!(
        staged_proposals.len(),
        1,
        "replayed wake-up after crash must not duplicate staged proposals"
    );

    // Delete `view.sqlite` and verify byte-for-byte identical rebuild across all 28 tables!
    let export_before = ledger.export_all_tables_canonical().unwrap();
    drop(ledger);
    fs::remove_file(home.join("ledger").join("view.sqlite")).unwrap();
    let mut rebuilt = Ledger::open(home).unwrap();
    let rep = rebuilt.rebuild().unwrap();
    assert!(rep.verdict_mismatches.is_empty());
    assert!(rebuilt.verify().unwrap());
    let export_after = rebuilt.export_all_tables_canonical().unwrap();
    assert_eq!(export_before, export_after);
}

// ---------------------------------------------------------------------------
// 7. M5-18 & M6 `hx status` and `hx status --morning` views
// ---------------------------------------------------------------------------

#[test]
fn test_m5_18_and_m6_status_and_morning_views() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mut ledger = Ledger::open(home).unwrap();
    attest_provider(&mut ledger, "claude", "private");

    let now = Utc::now();

    // Goal 1: active with done rule, locked judge, relation, observations, actions, canary, strategist & debrief.
    let g1 = add_charter(
        &mut ledger,
        "Grow subscriber channel responsibly",
        true,
        0.05,
    );
    set_strategist_mode(&mut ledger, &g1, StrategistMode::Propose, "owner").unwrap();
    ledger
        .append(
            "charter.changed",
            "owner",
            json!({
                "id": g1,
                "state": CharterState::Active.as_str(),
                "done_rule": {
                    "metric": "subscribers",
                    "op": ">=",
                    "value": 1000.0,
                    "origin": "observed",
                    "rung": "outcome"
                }
            }),
        )
        .unwrap();

    // Goal 2: draft awaiting plan adoption + tested judge awaiting lock.
    let g2 = add_charter(&mut ledger, "Refine essay clarity", false, 0.05);

    let (base_id, _, _) = seed_base_and_judge(&mut ledger, &g1, "k1", "blocks");
    let report_blob = ledger.store_blob(b"{\"passed\":true}").unwrap();
    ledger
        .append(
            "judge.tested",
            "bench",
            json!({
                "judge": "k1",
                "report": report_blob,
                "passed": true,
                "failed": [],
                "agreement": 0.87
            }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({
                "id": "k2",
                "goal": g2,
                "version": 1,
                "kind": "pairwise",
                "state": "tested"
            }),
        )
        .unwrap();

    // Open exploit + open judge issue.
    ledger
        .append(
            "exploit.changed",
            "bench",
            json!({
                "id": "z1",
                "judge": "k1",
                "state": "open",
                "mechanism": "clickbait_padding"
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_issue1",
                "kind": "issue",
                "statement": "Judge overrates repetition",
                "origin": "derived",
                "class": "private",
                "judge": "k1",
                "stage": "rubric",
                "direction": "over"
            }),
        )
        .unwrap();

    // Relation + observations.
    ledger
        .append(
            "calibration.recorded",
            "bench",
            json!({
                "id": "x_rel1",
                "lineage": "main",
                "evaluator_id": "eval0",
                "error": 0.08,
                "kind": "relation",
                "from_metric": "retention_3s",
                "to_metric": "subscribers",
                "slope": 500.0,
                "intercept": 100.0,
                "residual": 12.5,
                "points": 24,
                "state": "proven"
            }),
        )
        .unwrap();
    ledger
        .append(
            "observation.recorded",
            "watcher",
            json!({"id": "o1", "metric": "retention_3s", "value": 0.65, "source": "interface"}),
        )
        .unwrap();
    ledger
        .append(
            "observation.recorded",
            "watcher",
            json!({"id": "o2", "metric": "subscribers", "value": 420.0, "source": "interface"}),
        )
        .unwrap();

    // Actions across states + approval canary (stopped after owner approval).
    for (aid, state, mode, payload, canary) in [
        ("a1", "staged", "manual", "p1", false),
        ("a2", "handed", "manual", "p2", false),
        ("a3", "sent", "interface", "p3", false),
        ("a4", "unknown", "interface", "p4", false),
        ("a_canary", "refused", "interface", "p_canary", true),
    ] {
        ledger
            .append(
                "action.changed",
                "release",
                json!({
                    "id": aid,
                    "goal": g1,
                    "type": "post",
                    "mode": mode,
                    "payload": payload,
                    "state": state,
                    "canary": canary,
                    "canary_approved": canary
                }),
            )
            .unwrap();
    }

    // Owner rating minutes, strategist wake-up with `hx talk` minutes, waiting proposal, and debrief minutes.
    ledger
        .append(
            "rating.recorded",
            "owner",
            json!({
                "set": "anc1",
                "pair": "pair1",
                "choice": "a",
                "use": "fresh",
                "goal": g1,
                "minutes": 6.5
            }),
        )
        .unwrap();
    ledger
        .append(
            "strategist.woke",
            "runner",
            json!({
                "id": "sr1",
                "goal": g1,
                "trigger": "talk",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "quota_before": 0.0,
                "quota_after": 0.01,
                "owner_minutes": 4.5,
                "ended_at": now.to_rfc3339()
            }),
        )
        .unwrap();
    ledger
        .append(
            "proposal.changed",
            "runner",
            json!({
                "id": "pr1",
                "goal": g1,
                "run": "sr1",
                "action": "ask",
                "state": "staged",
                "payload": {"kind": "account", "statement": "Compare hook formats"}
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q_deb",
                "kind": "build",
                "statement": "Test pacing",
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "goal": g1,
                "base": base_id
            }),
        )
        .unwrap();
    let brief_blob = ledger.store_blob(b"brief").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_deb",
                "question": "q_deb",
                "family": "claude",
                "provider": "claude",
                "model": "claude-sonnet",
                "tool_version": "2.1.0",
                "brief": brief_blob,
                "state": "running"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l_deb", "state": "closed", "end_class": "OK"}),
        )
        .unwrap();
    let tr_blob = ledger.store_blob(b"debrief transcript").unwrap();
    ledger
        .append(
            "debrief.recorded",
            "runner",
            json!({
                "id": "db1",
                "leg": "l_deb",
                "mode": "resume",
                "provider": "claude",
                "transcript": tr_blob,
                "seconds": 180.0
            }),
        )
        .unwrap();

    // Release writer handle (supervisor stopped) and verify read-only status & morning views!
    drop(ledger);

    let status = read_status_view(home, now).unwrap();
    assert_eq!(status.goals.len(), 2);
    let gs1 = status.goals.iter().find(|g| g.goal_id == g1).unwrap();
    assert_eq!(gs1.statement, "Grow subscriber channel responsibly");
    assert!(gs1
        .done_rule
        .as_deref()
        .is_some_and(|d| d.contains("subscribers >= 1000")));
    assert!(gs1
        .done_distance
        .as_deref()
        .is_some_and(|d| d.contains("580.0000")));
    assert_eq!(gs1.judge_id.as_deref(), Some("k1"));
    assert_eq!(gs1.judge_trust, Some(0.87));
    assert_eq!(gs1.audit_uses, 2);
    assert_eq!(gs1.audit_uses_max, Some(20));
    assert_eq!(gs1.relations.len(), 1);
    assert_eq!(gs1.actions_by_state.get("staged"), Some(&1));
    assert_eq!(gs1.actions_by_state.get("sent"), Some(&1));
    assert!((gs1.owner_rating_minutes_week - 6.5).abs() < 1e-6);
    assert!((gs1.owner_talk_minutes_week - 4.5).abs() < 1e-6);
    assert!((gs1.owner_debrief_minutes_week - 3.0).abs() < 1e-6);
    assert_eq!(gs1.waiting_proposals, 1);

    let decision_kinds: BTreeSet<&str> = status
        .needs_decision
        .iter()
        .map(|i| i.kind.as_str())
        .collect();
    for expected in [
        "plan_awaits_owner",
        "judge_awaits_lock",
        "open_exploit",
        "judge_issue",
        "action_awaits_approval",
        "action_manual_pending",
        "action_unknown",
        "proposal_awaits_owner",
    ] {
        assert!(
            decision_kinds.contains(expected),
            "missing '{expected}' in needs_decision: {decision_kinds:?}"
        );
    }

    let screen = format_status_one_screen(&status);
    assert!(screen.contains("Goals:"));
    assert!(screen.contains("Grow subscriber channel responsibly"));
    assert!(screen.contains("rating=6.5m talk=4.5m debrief=3.0m"));
    assert!(screen.contains("proposal_awaits_owner"));

    let morning = build_morning_view(home, now).unwrap();
    assert_eq!(morning.judge_health.len(), 2);
    assert_eq!(morning.relation_predictions.len(), 1);
    assert_eq!(
        morning.relation_predictions[0].latest_observed_value,
        Some(420.0)
    );
    assert_eq!(morning.relation_predictions[0].predicted_value, Some(425.0));
    assert_eq!(morning.actions_summary.sent, 1);
    assert_eq!(morning.actions_summary.handed, 1);
    assert_eq!(morning.actions_summary.unknown, 1);
    assert_eq!(morning.approval_canaries.total_canaries, 1);
    assert_eq!(morning.approval_canaries.stopped_canaries, 1);
    assert_eq!(morning.approval_canaries.owner_approved_canaries, 1);
    assert_eq!(morning.strategist_summary.len(), 1);
    assert_eq!(morning.strategist_summary[0].waiting_proposals, 1);
    assert_eq!(morning.strategist_summary[0].debriefs_total, 1);

    assert!(morning.markdown.contains("## 10. Judge Health"));
    assert!(morning
        .markdown
        .contains("## 12. Relation Predictions vs Observations"));
    assert!(morning
        .markdown
        .contains("## 13. Actions and Approval Canaries"));
    assert!(morning.markdown.contains("## 14. Strategist Summary"));
}
