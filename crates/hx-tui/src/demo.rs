//! Interactive `--demo` mode: seeds a clean temporary `$HX_HOME` with a rich,
//! realistic, fully valid `Ledger` so every keystroke runs against real ledger state.
//!
//! Zero local paths, zero secrets, zero real vendor calls!

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{Duration, Utc};
use hx_bench::doctor::{AttestSubject, Provider, DOCTOR_ITEMS};
use hx_bench::strategist_runner::{
    StrategistSessionContext, StrategistSessionResponse, StrategistSessionRunner,
};
use hx_bench::supervisor::SupervisorLock;
use hx_core::{
    prepend_hard_ledger_header, record_charter, record_strategist_notebook, set_fleet_config,
    set_strategist_enabled, set_strategist_mode, sha256_hex, stage_or_file_proposal,
    upsert_provider_slot, upsert_routing_rule, FleetResourceConfig, Ledger, ProposalAction,
    ProposalRequest, ProviderSlot, RouteFallback, RoutingRule, StrategistMode,
};
use serde_json::json;
use tempfile::TempDir;

use crate::actions::TuiResult;

/// Holds the temporary `$HX_HOME` directory for `--demo` mode (cleaned up automatically on drop).
pub struct DemoWorkspace {
    _dir: TempDir,
    pub home: std::path::PathBuf,
}

impl DemoWorkspace {
    pub fn create() -> TuiResult<Self> {
        let dir = TempDir::new()?;
        let home = dir.path().to_path_buf();
        seed_demo_ledger(&home)?;
        Ok(Self { _dir: dir, home })
    }
}

/// Seeds a rich, realistic, fully valid `Ledger` in `home` for interactive `--demo` mode.
///
/// Includes:
/// - Active goal charter `g1` with strategist enabled in `propose` mode
/// - Champion base `b1` (calibrated) + 4-piece stack (`p1..p4`) with gain trajectory
/// - Chance `P_now = 0.78` vs `pass_mark = 1480.0` + staged release
/// - 3-family quota windows (Claude, Codex, Agy — 5h & weekly)
/// - 5 work legs:
///   - `l1` (`closed`, Claude, accepted +0.42)
///   - `l2` (`closed`, GPT, UNSTEERED exploratory surprise leg +0.68!)
///   - `l3` (`closed`, Gemini, accepted +0.31)
///   - `l4` (`running`, Claude, active live job — triggers `LEG_RUNNING` guard in Debrief!)
///   - `l5` (`closed`, GPT, EMBARGOED — strictly hidden from Feed!)
/// - 3 waiting strategist proposals (`pr1`, `pr2`, `pr3`)
/// - 1 pending manual action approval (`a1`)
/// - 3 blind A/B rating pairs in `anchor_set` `n1` (stripped of lineage/model metadata in UI!)
/// - Full `D-01..D-25` doctor records + owner attestations
/// - Initial strategist notebook & welcome digest with real record-ID citations
pub fn seed_demo_ledger(home: &Path) -> TuiResult<()> {
    let mut ledger = Ledger::open(home)?;
    let now = Utc::now();

    // 1. Owner attestations & clearances so strategist and debrief checks pass cleanly.
    for (prov, tier, clearance) in [
        (Provider::Claude, "max-20x", "private"),
        (Provider::Codex, "pro", "private"),
        (Provider::Agy, "ultra", "open"),
    ] {
        for (subj, val) in [
            (AttestSubject::PlanTier, tier),
            (AttestSubject::TrainingSwitch, "off"),
            (AttestSubject::Overflow, "off"),
            (AttestSubject::ApiCredits, "none"),
            (AttestSubject::Clearance, clearance),
        ] {
            ledger.append(
                "attest.recorded",
                "owner",
                json!({
                    "provider": prov.as_str(),
                    "subject": subj.as_str(),
                    "value": val,
                }),
            )?;
        }
    }
    ledger.append(
        "attest.recorded",
        "owner",
        json!({
            "provider": "claude",
            "subject": "account_verified",
            "value": "yes",
        }),
    )?;
    ledger.append(
        "attest.recorded",
        "owner",
        json!({
            "provider": "claude",
            "subject": "action_terms",
            "value": "permitted",
        }),
    )?;

    // 2. Lease (+12h), heartbeat, and bar.
    let lease_until = (now + Duration::hours(12)).to_rfc3339();
    ledger.append(
        "control.changed",
        "owner",
        json!({
            "control": "lease",
            "active": true,
            "until": lease_until,
        }),
    )?;
    ledger.append(
        "heartbeat.sent",
        "supervisor",
        json!({
            "state": "running",
        }),
    )?;
    ledger.append(
        "bar.read",
        "watcher",
        json!({
            "bar": 1465.0,
            "step": 15.0,
            "source": "demo-bar",
        }),
    )?;

    // 3. Goal charter `g1` (private, strategist enabled, propose mode).
    let charter_toml = r#"
[goal]
statement = "Raise throughput on the toy kernel pack while keeping memory flat"
horizon = "2027-01-15T00:00:00Z"
class = "private"

[done]
text = "Reach 1480.0 verified score with calibrated margin and zero regressions"

[budget]
strategist_share = 0.05
owner_minutes_per_week = 30.0
money = 0.0

[strategist]
enabled = true
mode = "propose"
provider = "claude"
"#;
    let goal_id = "g1".to_string();
    record_charter(&mut ledger, &goal_id, charter_toml, "owner")?;
    set_strategist_enabled(&mut ledger, &goal_id, true, "owner")?;
    set_strategist_mode(&mut ledger, &goal_id, StrategistMode::Propose, "owner")?;

    // 4. Artifacts, base `b1`, calibration, and 4-piece stack (`p1..p4`).
    let base_art = sha256_hex(b"demo-base-artifact-v1");
    ledger.append(
        "artifact.built",
        "bench",
        json!({
            "hash": base_art,
            "commit": "a1b2c3d4e5f60001",
            "use": "candidate",
            "exact": true,
            "toolchain": "rustc 1.100.1",
            "flags": "-O3",
        }),
    )?;
    ledger.append(
        "base.changed",
        "bench",
        json!({
            "id": "b1",
            "commit": "a1b2c3d4e5f60001",
            "artifact": base_art,
            "origin": "ours",
            "lineage": "main",
            "pieces": ["p1", "p2", "p3", "p4"],
            "class": "private",
            "owner_confirmed": true,
            "audit": "pass",
        }),
    )?;
    ledger.append(
        "calibration.recorded",
        "bench",
        json!({
            "id": "x1",
            "lineage": "main",
            "evaluator_id": "eval-1",
            "local_mean": 1492.4,
            "official_mean": 1489.1,
            "offset": -3.3,
            "error": 1.15,
            "kind": "relation",
            "from_metric": "local_throughput",
            "to_metric": "official_score",
            "slope": 0.992,
            "intercept": 8.4,
            "residual": 0.85,
            "points": 14,
            "state": "proven",
        }),
    )?;

    let stack_defs = [
        ("p1", "confirmed", "sw_tile_pack", 0.42, 0.06, "b1"),
        ("p2", "confirmed", "sw_unsteered_prefetch", 0.68, 0.08, "b1"),
        ("p3", "provisional", "sw_simd_shuffle", 0.31, 0.07, "b1"),
        ("p4", "rider", "sw_arena_reuse", 0.14, 0.05, "b1"),
    ];
    for (pid, st, sw, val, se, base) in stack_defs {
        let patch_body = format!(
            "--- a/src/{sw}.rs\n+++ b/src/{sw}.rs\n@@ -1 +1 @@\n+// demo patch {pid} ({sw})\n"
        );
        let ph = ledger.store_blob(patch_body.as_bytes())?;
        ledger.append(
            "piece.changed",
            "bench",
            json!({
                "id": pid,
                "state": st,
                "patch": ph,
                "switch": sw,
                "value": val,
                "se": se,
                "base": base,
                "class": "private",
            }),
        )?;
    }

    // 5. Staged release with `chance = 0.78`.
    let report_hash = ledger.store_blob(b"{\"clean\":true,\"canaries\":0}")?;
    let tree_hash = sha256_hex(b"demo-release-tree-r1");
    ledger.append(
        "release.changed",
        "release",
        json!({
            "id": "r1",
            "tree": tree_hash,
            "state": "staged",
            "chance": 0.78,
            "export_report": report_hash,
        }),
    )?;

    // 6. Questions & 5 Legs (1 running, 1 unsteered surprise, 1 embargoed, 2 closed normal).
    let q_defs = [
        (
            "q1",
            "build",
            "Optimize cache-line tiling in inner reduction kernel",
            Some("cache_tiling"),
            false,
            "closed",
        ),
        (
            "q2",
            "build",
            "Unsteered lane: explore branchless prefetch layout on hot ring",
            Some("unsteered_ring"),
            true,
            "closed",
        ),
        (
            "q3",
            "build",
            "Vectorize 4-wide shuffle across boundary lanes",
            Some("simd_lanes"),
            false,
            "closed",
        ),
        (
            "q4",
            "build",
            "Investigate scratchpad alignment under burst batching",
            Some("scratch_align"),
            false,
            "active",
        ),
        (
            "q5",
            "build",
            "Embargoed blind trial pair on speculative fusion pass",
            Some("fusion_embargo"),
            false,
            "open",
        ),
    ];
    for (qid, kind, stmt, pool, unsteered, state) in q_defs {
        ledger.append(
            "question.created",
            "owner",
            json!({
                "id": qid,
                "kind": kind,
                "statement": stmt,
                "pool": pool,
                "class": "private",
                "origin": "owner",
                "unsteered": unsteered,
                "card_allowance": 3,
                "goal": goal_id,
                "base": "b1",
            }),
        )?;
        if state != "open" {
            ledger.append(
                "question.changed",
                "supervisor",
                json!({
                    "id": qid,
                    "state": state,
                }),
            )?;
        }
    }

    // Price claims for open pools.
    ledger.append(
        "claim.added",
        "bench",
        json!({
            "id": "c1",
            "kind": "price",
            "statement": "Measured ceiling of memory copy overhead in scratchpad path",
            "origin": "measured",
            "base": "b1",
            "class": "private",
            "removed": "scratchpad_copy",
            "value": 0.94,
            "se": 0.08,
            "jobs": 4,
            "pool": "scratch_align",
        }),
    )?;
    ledger.append(
        "claim.added",
        "bench",
        json!({
            "id": "c2",
            "kind": "price",
            "statement": "Measured ceiling of boundary lane shuffle latency",
            "origin": "measured",
            "base": "b1",
            "class": "private",
            "removed": "lane_shuffle",
            "value": 0.52,
            "se": 0.06,
            "jobs": 3,
            "pool": "simd_lanes",
        }),
    )?;

    // Helper for seeding legs + series + verdicts.
    let judge_lock = sha256_hex(b"demo-judge-lock-v1");
    let leg_specs = [
        (
            "l1",
            "q1",
            "claude",
            "claude",
            "claude-opus-4-6",
            "closed",
            "a1b2c3d4e5f61001",
            "# Brief for l1\n\nTarget: cache_tiling pool on base b1.\nMeasure via `./ask measure`.",
            Some(json!({
                "answer": "improved",
                "summary": "Tiled inner reduction by 64B cache lines; verified +0.42 gain with zero regressions.",
                "evidence": ["v1"],
                "cards": [],
                "surprises": [],
                "unfinished": ""
            })),
            Some(("s1", "v1", "accepted", 0.42, 0.06, 4)),
            false,
        ),
        (
            "l2",
            "q2",
            "gpt",
            "codex",
            "gpt-5.3-codex",
            "closed",
            "a1b2c3d4e5f61002",
            "# Brief for l2 (UNSTEERED LANE)\n\nExploratory lane protected from strategist steering (D62).",
            Some(json!({
                "answer": "improved",
                "summary": "Unsteered discovery: branchless prefetch ring cut L2 misses by 38% (+0.68 verified).",
                "evidence": ["v2"],
                "cards": [{"statement": "L2 ring stalls drop sharply with stride-2 prefetch"}],
                "surprises": ["Unsteered prefetch layout outperformed tiled ceiling by +0.26 without extra registers"],
                "unfinished": ""
            })),
            Some(("s2", "v2", "accepted", 0.68, 0.08, 5)),
            false,
        ),
        (
            "l3",
            "q3",
            "gemini",
            "agy",
            "gemini-2.5-pro",
            "closed",
            "a1b2c3d4e5f61003",
            "# Brief for l3\n\nTarget: vectorize 4-wide shuffle across boundary lanes.",
            Some(json!({
                "answer": "improved",
                "summary": "4-wide SIMD lane shuffle delivered +0.31 gain cleanly across all seeds.",
                "evidence": ["v3"],
                "cards": [],
                "surprises": [],
                "unfinished": ""
            })),
            Some(("s3", "v3", "accepted", 0.31, 0.07, 4)),
            false,
        ),
        (
            "l4",
            "q4",
            "claude",
            "claude",
            "claude-opus-4-6",
            "running",
            "a1b2c3d4e5f61004",
            "# Brief for l4\n\nTarget: scratchpad alignment under burst batching. Currently active.",
            None,
            None,
            false,
        ),
        (
            "l5",
            "q5",
            "gpt",
            "codex",
            "gpt-5.3-codex",
            "closed",
            "a1b2c3d4e5f61005",
            "# Brief for l5\n\nTarget: embargoed speculative fusion pass.",
            Some(json!({
                "answer": "improved",
                "summary": "EMBARGOED_SECRET_SUMMARY_MUST_NEVER_APPEAR_IN_FEED",
                "evidence": [],
                "cards": [{"statement": "EMBARGOED_SECRET_CARD_TEXT"}],
                "surprises": ["EMBARGOED_SECRET_SURPRISE"],
                "unfinished": ""
            })),
            None,
            true,
        ),
    ];

    for (
        leg_id,
        qid,
        family,
        provider,
        model,
        state,
        commit,
        brief_md,
        result_opt,
        verdict_opt,
        is_embargoed,
    ) in leg_specs
    {
        let brief_hash = ledger.store_blob(brief_md.as_bytes())?;
        ledger.append(
            "leg.started",
            "runner",
            json!({
                "id": leg_id,
                "question": qid,
                "purpose": "work",
                "family": family,
                "provider": provider,
                "model": model,
                "tool_version": "demo-1.0",
                "base": "b1",
                "commit": "a1b2c3d4e5f60001",
                "brief": brief_hash,
                "session": format!("sess-{leg_id}"),
            }),
        )?;

        if state == "running" {
            ledger.append(
                "leg.changed",
                "runner",
                json!({
                    "id": leg_id,
                    "state": "running",
                    "commit": commit,
                }),
            )?;
        } else {
            let result_hash = match result_opt {
                Some(v) => Some(ledger.store_blob(&serde_json::to_vec(&v)?)?),
                None => None,
            };
            ledger.append(
                "leg.ended",
                "runner",
                json!({
                    "id": leg_id,
                    "state": "closed",
                    "end_class": "DONE",
                    "commit": commit,
                    "result": result_hash,
                    "agent_seconds": 184.0,
                }),
            )?;
        }

        if let Some((sid, vid, outcome, mean, se, jobs_used)) = verdict_opt {
            let cand_art = sha256_hex(format!("art-{leg_id}").as_bytes());
            ledger.append(
                "artifact.built",
                "bench",
                json!({
                    "hash": cand_art,
                    "commit": commit,
                    "use": "candidate",
                    "exact": true,
                    "toolchain": "rustc 1.100.1",
                    "flags": "-O3",
                }),
            )?;
            ledger.append(
                "series.opened",
                "bench",
                json!({
                    "id": sid,
                    "use": "candidate",
                    "question": qid,
                    "leg": leg_id,
                    "base": "b1",
                    "base_artifact": base_art,
                    "artifact": cand_art,
                    "evaluator_id": "eval-1",
                    "protocol_version": 1,
                    "judge_lock": judge_lock,
                }),
            )?;
            ledger.append(
                "verdict.recorded",
                "bench",
                json!({
                    "id": vid,
                    "series": sid,
                    "outcome": outcome,
                    "mean": mean,
                    "se": se,
                    "jobs_used": jobs_used,
                    "jobs": ["j1", "j2", "j3", "j4"],
                    "plan": {"min_effect": 0.15, "alpha": 0.05},
                    "protocol_version": 1,
                    "judge_lock": judge_lock,
                    "origin": "measured",
                    "rung": "local",
                }),
            )?;
        }

        if is_embargoed {
            // Active embargo claim on `l5` — `build_team_feed` strictly withholds both `l5` and `c3`!
            ledger.append(
                "claim.added",
                "runner",
                json!({
                    "id": "c3",
                    "kind": "card",
                    "statement": "EMBARGOED_SECRET_CLAIM_DO_NOT_LEAK",
                    "origin": "derived",
                    "leg": leg_id,
                    "base": "b1",
                    "class": "private",
                    "embargo": "blind_pair_active",
                }),
            )?;
        }
    }

    // Also add an unembargoed card from `l2` so cards show up cleanly in Feed.
    ledger.append(
        "claim.added",
        "runner",
        json!({
            "id": "c4",
            "kind": "card",
            "statement": "Stride-2 branchless prefetch eliminates L2 ring stalls on base b1 [v2]",
            "origin": "derived",
            "leg": "l2",
            "base": "b1",
            "class": "private",
        }),
    )?;

    // 7. Multi-Account Subscription Pools (4 slots), 1 explicit routing rule, fleet dial,
    //    and per-slot + vendor quota samples (5h & weekly).
    let slot_specs = [
        ("claude:1", "claude", "claude-opus-4-6", 85.0, "private"),
        ("claude:2", "claude", "claude-sonnet-4-6", 60.0, "private"),
        ("codex:main", "codex", "gpt-5.3-codex", 90.0, "private"),
        ("agy:main", "agy", "gemini-2.5-pro", 80.0, "open"),
    ];
    for (slot_id, vendor, model, share_pct, clearance) in slot_specs {
        let mut slot = ProviderSlot::new(slot_id, vendor)?;
        slot.model = Some(model.to_string());
        slot.share_pct = share_pct;
        slot.enabled = true;
        slot.max_concurrent = 1;
        upsert_provider_slot(&mut ledger, &slot, "owner")?;

        for (subj, val) in [
            ("overflow", "off"),
            ("training_switch", "off"),
            ("clearance", clearance),
        ] {
            ledger.append(
                "attest.recorded",
                "owner",
                json!({
                    "provider": slot_id,
                    "subject": subj,
                    "value": val,
                }),
            )?;
        }
    }

    let initial_rule = RoutingRule {
        rule_id: "rr-measure".to_string(),
        goal: Some(goal_id.clone()),
        question_kind: "measure-design".to_string(),
        tag: None,
        preferred_slot: Some("claude:1".to_string()),
        preferred_family: None,
        preferred_model: None,
        fallback: RouteFallback::Auto,
        enabled: true,
        note: Some("Prefer primary Opus slot for measurement design".to_string()),
    };
    upsert_routing_rule(&mut ledger, &initial_rule, "owner")?;

    set_fleet_config(
        &mut ledger,
        &FleetResourceConfig {
            max_total_legs: 3,
            auto_balance: true,
        },
        "owner",
    )?;

    let q_reset_5h = (now + Duration::hours(2) + Duration::minutes(40)).to_rfc3339();
    let q_reset_7d = (now + Duration::days(4) + Duration::hours(6)).to_rfc3339();
    let quota_samples = [
        ("claude", "5h", 0.58, &q_reset_5h),
        ("claude", "weekly", 0.44, &q_reset_7d),
        ("codex", "5h", 0.72, &q_reset_5h),
        ("codex", "weekly", 0.51, &q_reset_7d),
        ("agy", "5h", 0.34, &q_reset_5h),
        ("agy", "weekly", 0.29, &q_reset_7d),
        ("claude:1", "5h", 0.58, &q_reset_5h),
        ("claude:1", "weekly", 0.44, &q_reset_7d),
        ("claude:2", "5h", 0.24, &q_reset_5h),
        ("claude:2", "weekly", 0.18, &q_reset_7d),
        ("codex:main", "5h", 0.72, &q_reset_5h),
        ("codex:main", "weekly", 0.51, &q_reset_7d),
        ("agy:main", "5h", 0.34, &q_reset_5h),
        ("agy:main", "weekly", 0.29, &q_reset_7d),
    ];
    for (prov, win, used, resets_at) in quota_samples {
        ledger.append(
            "quota.sampled",
            "runner",
            json!({
                "provider": prov,
                "window": win,
                "used": used,
                "resets_at": resets_at,
                "source": "demo-telemetry",
                "plannable": true,
            }),
        )?;
    }

    // 8. 3 Waiting Strategist Proposals (`pr1`, `pr2`, `pr3`).
    let mut pr1 = ProposalRequest::ask(
        &goal_id,
        "combine",
        "Combine cache_tiling (p1) with unsteered branchless prefetch (p2) on base b1",
    );
    pr1.pool = Some("combine_p1_p2".to_string());
    pr1.sources = vec!["v1".to_string(), "v2".to_string()];
    pr1.card_allowance = Some(3);
    stage_or_file_proposal(&mut ledger, &pr1)?;

    let mut pr2 = ProposalRequest::ask(
        &goal_id,
        "build",
        "Eliminate scratchpad copy overhead priced at +0.94 in c1",
    );
    pr2.pool = Some("scratch_align".to_string());
    pr2.price = Some("c1".to_string());
    pr2.sources = vec!["c1".to_string()];
    pr2.card_allowance = Some(4);
    stage_or_file_proposal(&mut ledger, &pr2)?;

    let mut pr3 = ProposalRequest::target_action(&goal_id, ProposalAction::Pin, "q4");
    pr3.sources = vec!["c1".to_string()];
    pr3.statement = Some("Prioritize scratchpad alignment while c1 ceiling is fresh".to_string());
    stage_or_file_proposal(&mut ledger, &pr3)?;

    // 9. 1 Pending Manual Action Approval (`a1`).
    let act_payload = sha256_hex(b"demo-manual-action-payload-a1");
    ledger.append(
        "action.changed",
        "release",
        json!({
            "id": "a1",
            "goal": goal_id,
            "type": "publish_note",
            "mode": "manual",
            "payload": act_payload,
            "state": "staged",
            "canary": false,
        }),
    )?;

    // 10. 3 Blind A/B Rating Pairs in `anchor_set` `n1` (UI strips lineage/source strictly!).
    let item_specs = [
        (
            "it-1",
            "Compact branchless prefetch loop cuts L2 stall cycles without adding register pressure. All 12 deterministic verification seeds pass cleanly with flat peak RSS.",
            "secret_lineage_alpha",
            "claude-hidden-lineage",
        ),
        (
            "it-2",
            "Two-stage tiled reduction improves throughput by batching boundary lanes into 64-byte aligned segments. Minor setup overhead is amortized over medium and large batches.",
            "secret_lineage_beta",
            "gpt-hidden-lineage",
        ),
        (
            "it-3",
            "Zero-copy ring accumulator reuses aligned scratch buffers across sequential invocations, keeping tail latency tight under burst workloads.",
            "secret_lineage_gamma",
            "gemini-hidden-lineage",
        ),
        (
            "it-4",
            "Adaptive lane shuffle dynamically switches between scalar and 4-wide vector paths depending on remaining tail length, simplifying edge-case handling.",
            "secret_lineage_delta",
            "claude-hidden-lineage-2",
        ),
    ];
    let mut item_entries = Vec::new();
    for (iid, text, src, lin) in item_specs {
        let blob_hash = ledger.store_blob(text.as_bytes())?;
        item_entries.push(json!({
            "id": iid,
            "blob": blob_hash,
            "source": src,
            "lineage": lin,
        }));
    }
    let pairs_entries = json!([
        {"id": "n1-p01", "a": "it-1", "b": "it-2", "use": "test"},
        {"id": "n1-p02", "a": "it-3", "b": "it-4", "use": "fit"},
        {"id": "n1-p03", "a": "it-1", "b": "it-3", "use": "fresh"}
    ]);
    let anchor_hash = sha256_hex(
        serde_json::to_vec(&json!({"id": "n1", "items": &item_entries, "pairs": &pairs_entries}))?
            .as_slice(),
    );
    ledger.append(
        "anchors.recorded",
        "bench",
        json!({
            "id": "n1",
            "goal": goal_id,
            "hash": anchor_hash,
            "items": item_entries,
            "pairs": pairs_entries,
            "lineages": ["claude-hidden-lineage", "gpt-hidden-lineage", "gemini-hidden-lineage"]
        }),
    )?;

    // 11. Full D-01..D-25 Doctor report records.
    for spec in DOCTOR_ITEMS {
        for &tool in spec.tools {
            let answer = match (spec.id, tool) {
                (
                    "D-01" | "D-02" | "D-03" | "D-04" | "D-05" | "D-13" | "D-15" | "D-16" | "D-17"
                    | "D-18",
                    _,
                ) => "yes",
                ("D-06" | "D-07" | "D-08" | "D-09" | "D-10" | "D-11" | "D-12", _) => "yes",
                ("D-14" | "D-19" | "D-20" | "D-21", _) => "yes",
                ("D-24", Provider::Claude) => "yes",
                ("D-24", _) => "unknown",
                ("D-25", Provider::Claude | Provider::Codex) => "yes",
                ("D-25", Provider::Agy) => "unknown",
                _ => "unknown",
            };
            ledger.append(
                "doctor.recorded",
                "supervisor",
                json!({
                    "item": spec.id,
                    "tool": tool.as_str(),
                    "answer": answer,
                    "checked_by": if spec.owner_attested { "owner" } else { "program" },
                    "value": spec.summary,
                }),
            )?;
        }
    }

    // 12. Initial Strategist Notebook & Welcome Digest (strictly citing real ledger IDs!).
    let nb_text = "\
# Strategist Notebook (g1)
- Confirmed champion base b1 calibrated via [x1] with 14 points [x1].
- Unsteered lane leg [l2] delivered +0.68 [v2] via branchless prefetch [c4].
- Cache tiling verified at +0.42 [v1]; SIMD shuffle verified at +0.31 [v3].
- Largest open measured ceiling is scratchpad copy at +0.94 [c1].
";
    let digest_body = "\
Welcome to Mission Control. Verified gains stacked on b1:
- Cache tiling: +0.42 [v1]
- Unsteered branchless prefetch: +0.68 [v2]
- SIMD lane shuffle: +0.31 [v3]
Notice the unsteered lane surprise on [l2]: branchless prefetch beat the tiled ceiling and unlocks a clean combine with [v1].
Three proposals ([pr1], [pr2], [pr3]) are staged in Decisions awaiting your confirmation — zero execution has been auto-filed.";
    let run_id = ledger.next_id("sr")?;
    ledger.append(
        "strategist.woke",
        "runner",
        json!({
            "id": run_id,
            "goal": goal_id,
            "trigger": "digest",
            "provider": "claude",
            "model": "demo-strategist-stub",
            "tool_version": "0.1.0-demo",
            "started_at": now.to_rfc3339(),
            "ended_at": now.to_rfc3339(),
        }),
    )?;
    let _ = prepend_hard_ledger_header(&ledger, &goal_id, digest_body)?;
    record_strategist_notebook(
        &mut ledger,
        &goal_id,
        &run_id,
        nb_text,
        Some(digest_body),
        false,
    )?;

    // Record slight strategist budget share used (0.012 / 0.05).
    ledger.append(
        "control.changed",
        "runner",
        json!({
            "control": format!("strategist_budget:{goal_id}"),
            "used": 0.012,
        }),
    )?;

    Ok(())
}

/// Context-aware offline stub strategist used by `[4] Strategist` (`hx talk`).
///
/// NEVER calls a real live vendor model! Reads the real filtered `StrategistLedgerSnapshot`,
/// cites real ledger record IDs in both reply and notebook (passing strict M6-T04 citation
/// validation), and optionally stages a live method-free proposal when the owner asks to
/// propose or explore a direction.
#[derive(Debug, Default)]
pub struct DemoStrategistRunner;

impl StrategistSessionRunner for DemoStrategistRunner {
    fn run_session(
        &self,
        ctx: &StrategistSessionContext,
    ) -> hx_bench::common::Result<StrategistSessionResponse> {
        let prompt = ctx
            .owner_prompt
            .as_deref()
            .unwrap_or("Give me a strategic update.");
        let lower = prompt.to_ascii_lowercase();

        let mut reply_lines = Vec::new();
        let mut nb_lines = vec![format!("# Strategist Notebook ({})", ctx.goal_id)];

        if let Some(base) = ctx.snapshot.bases.last() {
            reply_lines.push(format!(
                "Base {} (lineage {}) is the current confirmed ground truth.",
                base.id, base.lineage
            ));
            nb_lines.push(format!("- Current base {} on {}.", base.id, base.lineage));
        }

        if let Some(v) = ctx.snapshot.verdicts.last() {
            reply_lines.push(format!(
                "Latest verified verdict is {}: {} (mean {:+.2} ± {:.2}) [{}].",
                v.id, v.outcome, v.mean, v.se, v.id
            ));
            nb_lines.push(format!(
                "- Latest verdict {} ({}) mean={} [{}].",
                v.id, v.outcome, v.mean, v.id
            ));
        }

        if let Some(unsteered) = ctx
            .snapshot
            .leg_outcomes
            .iter()
            .find(|l| l.unsteered && !l.surprises.is_empty())
        {
            reply_lines.push(format!(
                "Unsteered leg [{}] surfaced a high-signal surprise on its branchless prefetch layout.",
                unsteered.leg_id
            ));
        }

        // Top measured price claim if present.
        let top_price = ctx
            .snapshot
            .claims
            .iter()
            .find(|c| c.kind == "price" && !c.stale);
        if let Some(price) = top_price {
            if let Some(val) = price.value {
                reply_lines.push(format!(
                    "Largest fresh measured ceiling is {} at {:+.2} [{}].",
                    price.pool.as_deref().unwrap_or("pool"),
                    val,
                    price.id
                ));
                nb_lines.push(format!("- Open measured ceiling {} [{}].", val, price.id));
            }
        }

        // Stage a live routing proposal when owner gives a routing instruction, or a method-free
        // accounting proposal when owner asks to propose/stage/queue a new question!
        let mut proposals = Vec::new();
        let wants_route = lower.contains("route")
            || lower.contains("use codex")
            || lower.contains("use claude")
            || lower.contains("use agy")
            || lower.contains("use gemini")
            || lower.contains("use gpt")
            || lower.contains("for build")
            || lower.contains("for combine")
            || lower.contains("for account")
            || lower.contains("for lift")
            || lower.contains("for measure-design");

        if wants_route {
            let question_kind = if lower.contains("measure-design") || lower.contains("measure") {
                "measure-design"
            } else if lower.contains("judge-build") || lower.contains("judge") {
                "judge-build"
            } else if lower.contains("combine") {
                "combine"
            } else if lower.contains("account") {
                "account"
            } else if lower.contains("lift") {
                "lift"
            } else {
                "build"
            };
            let (pref_slot, pref_family, target_label) = if lower.contains("claude:2") {
                (Some("claude:2".to_string()), None, "claude:2")
            } else if lower.contains("claude:1") {
                (Some("claude:1".to_string()), None, "claude:1")
            } else if lower.contains("codex:main") {
                (Some("codex:main".to_string()), None, "codex:main")
            } else if lower.contains("agy:main") {
                (Some("agy:main".to_string()), None, "agy:main")
            } else if lower.contains("codex") {
                (Some("codex:main".to_string()), None, "codex:main")
            } else if lower.contains("gpt") {
                (None, Some("gpt".to_string()), "fam:gpt")
            } else if lower.contains("claude") {
                (Some("claude:1".to_string()), None, "claude:1")
            } else if lower.contains("agy") {
                (Some("agy:main".to_string()), None, "agy:main")
            } else if lower.contains("gemini") {
                (None, Some("gemini".to_string()), "fam:gemini")
            } else {
                (Some("codex:main".to_string()), None, "codex:main")
            };
            let fallback = if lower.contains("wait") || lower.contains("strict") {
                RouteFallback::Wait
            } else {
                RouteFallback::Auto
            };
            let mut req = ProposalRequest::route(
                &ctx.goal_id,
                question_kind,
                pref_slot,
                pref_family,
                None,
                fallback,
                None,
            )
            .with_route_note(format!(
                "Owner routing request: {question_kind} -> {target_label} [{}]",
                fallback.as_str()
            ));
            if let Some(v) = ctx.snapshot.verdicts.last() {
                req.sources.push(v.id.clone());
            }
            proposals.push(req);
            reply_lines.push(format!(
                "Staged routing proposal ({question_kind} -> {target_label} [{}]) in Decisions -> Proposals for your confirmation (unsteered lane exempt per D62).",
                fallback.as_str()
            ));
        } else if lower.contains("propose") || lower.contains("stage") || lower.contains("queue") {
            let unique_tag = ctx.run_id.clone();
            let mut req = ProposalRequest::ask(
                &ctx.goal_id,
                "account",
                format!("Account remaining tail latency budget after run {unique_tag}"),
            );
            req.pool = Some(format!("tail_budget_{unique_tag}"));
            if let Some(v) = ctx.snapshot.verdicts.last() {
                req.sources.push(v.id.clone());
            }
            req.card_allowance = Some(3);
            proposals.push(req);
            reply_lines.push(
                "Staged a new method-free accounting proposal in Decisions -> Proposals for your approval."
                    .to_string(),
            );
        } else {
            let staged_ids: Vec<&str> = ctx
                .snapshot
                .proposals
                .iter()
                .filter(|p| p.state == "staged")
                .map(|p| p.id.as_str())
                .collect();
            if !staged_ids.is_empty() {
                let tags: Vec<String> = staged_ids.iter().map(|id| format!("[{id}]")).collect();
                reply_lines.push(format!(
                    "Waiting proposals ready for your review: {}.",
                    tags.join(", ")
                ));
            }
        }

        let reply_text = reply_lines.join("\n");
        let notebook_text = nb_lines.join("\n") + "\n";

        Ok(StrategistSessionResponse {
            reply: Some(reply_text.clone()),
            notebook: Some(notebook_text),
            digest_body: Some(reply_text),
            proposals,
            attempted_actions: Vec::new(),
            quota_used_delta: 0.002,
            owner_minutes: 1.5,
            tokens: None,
            flagged_discovery_record: None,
        })
    }
}

/// Advances the live demo simulation by one subtle telemetry tick when the owner presses `[Space]`
/// in `--demo` mode: nudges quota pacing, refreshes heartbeat, and updates `P_now` smoothly!
pub fn simulate_demo_tick(home: &Path, tick_count: u64) -> TuiResult<String> {
    let _lock = SupervisorLock::acquire(home)?;
    let mut ledger = Ledger::open(home)?;
    let now = Utc::now();
    let phase = (tick_count % 6) as f64;

    ledger.append(
        "heartbeat.sent",
        "supervisor",
        json!({ "state": "running" }),
    )?;

    // Gently advance 5h quota windows (vendor + per-slot) so spring bars visibly glide.
    let reset_5h = (now + Duration::hours(2) + Duration::minutes(35)).to_rfc3339();
    let updates: BTreeMap<&str, f64> = BTreeMap::from([
        ("claude", (0.58 + phase * 0.03).min(0.84)),
        ("codex", (0.72 + phase * 0.025).min(0.89)),
        ("agy", (0.34 + phase * 0.04).min(0.75)),
        ("claude:1", (0.58 + phase * 0.03).min(0.84)),
        ("claude:2", (0.24 + phase * 0.035).min(0.56)),
        ("codex:main", (0.72 + phase * 0.025).min(0.89)),
        ("agy:main", (0.34 + phase * 0.04).min(0.75)),
    ]);
    for (prov, used) in updates {
        ledger.append(
            "quota.sampled",
            "runner",
            json!({
                "provider": prov,
                "window": "5h",
                "used": used,
                "resets_at": reset_5h,
                "source": "demo-sim-tick",
                "plannable": true,
            }),
        )?;
    }

    // Gently nudge staged release chance `P_now` upward so the chance gauge animates.
    let new_chance = (0.78 + phase * 0.025).min(0.92);
    let tree_hash = sha256_hex(b"demo-release-tree-r1");
    ledger.append(
        "release.changed",
        "release",
        json!({
            "id": "r1",
            "tree": tree_hash,
            "state": "staged",
            "chance": new_chance,
        }),
    )?;

    Ok(format!(
        "Simulated live telemetry tick #{} (P_now -> {:.1}%)",
        tick_count + 1,
        new_chance * 100.0
    ))
}
