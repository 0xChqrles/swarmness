//! The demo: a real ledger with invented records in a temporary home, and stand-ins for the
//! models that would answer. No vendor tool is called.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use chrono::{Duration, Utc};
use hx_bench::debrief::{
    DebriefLaunchContext, DebriefProviderRunner, DebriefSessionOutput, DebriefTurn,
};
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
use crate::text::plain;

/// The temporary home of the demo, deleted on drop.
pub struct DemoWorkspace {
    _dir: TempDir,
    pub home: std::path::PathBuf,
}

impl DemoWorkspace {
    /// Seeded on the spot, and gone with the value.
    pub fn fresh() -> TuiResult<Self> {
        let dir = TempDir::new()?;
        seed_demo_ledger(dir.path())?;
        crate::demo_history::backdate(dir.path())?;
        let home = dir.path().to_path_buf();
        Ok(Self { _dir: dir, home })
    }

    /// The same, seeded once per process and copied after that: tests open it hundreds of times.
    pub fn create() -> TuiResult<Self> {
        static TEMPLATE: Mutex<Option<DemoWorkspace>> = Mutex::new(None);
        let mut template = TEMPLATE.lock().unwrap_or_else(PoisonError::into_inner);
        if template.is_none() {
            *template = Some(Self::fresh()?);
        }
        let dir = TempDir::new()?;
        if let Some(source) = template.as_ref() {
            copy_tree(&source.home, dir.path())?;
        }
        let home = dir.path().to_path_buf();
        Ok(Self { _dir: dir, home })
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Seeds an invented ledger with something of everything that a screen can show: legs at work,
/// ended and sealed, a surprise, and one of each thing that waits for the owner.
fn seed_demo_ledger(home: &Path) -> TuiResult<()> {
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
        ("p2", "confirmed", "sw_prefetch", 0.68, 0.08, "b1"),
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
    let tree_hash = sha256_hex(b"demo-release-tree-r1");
    let files = [
        "NOTES.md",
        "src/reduce.rs",
        "src/prefetch.rs",
        "tests/seeds.rs",
    ]
    .map(|path| json!({ "path": path, "sha256": sha256_hex(path.as_bytes()) }));
    let report = json!({
        "tree": tree_hash,
        "parent": sha256_hex(b"demo-public-tree"),
        "files": files,
        "left_out": 3,
        "notes": ledger.store_blob(b"Reads the next block early.")?,
        "diff_hash": ledger.store_blob(b"--- a/src/reduce.rs\n+++ b/src/reduce.rs\n")?,
        "credits": [],
        "scan": {
            "canaries_searched": 2,
            "claims_searched": 14,
            "prices_searched": 6,
            "record_ids_searched": 40,
            "deployment_patterns_searched": 3,
            "matches": 0,
        },
        "rules_reading": { "reader": "owner", "diff_hash": "", "ranges_by_file": {} },
        "becomes_open": [],
    });
    let report_hash = ledger.store_blob(report.to_string().as_bytes())?;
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
            "Fetch the next block early, without a branch",
            Some("hot_ring"),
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
            "statement": "Copying memory through the scratchpad",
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
            "statement": "Shuffling lanes at the boundary",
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
            "# Brief for l2\n\nThe free lane: no hint from the strategist, any idea will do.",
            Some(json!({
                "answer": "improved",
                "summary": "Fetching early without a branch cut cache misses by 38%.",
                "evidence": ["v2"],
                "cards": [{"statement": "L2 ring stalls drop sharply with stride-2 prefetch"}],
                "surprises": ["It beat the best that tiling could give, and used no extra register"],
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
            "statement": "Fetching two blocks ahead removes the cache stalls [v2]",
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
        "Try the tiling and the early fetch together",
    );
    pr1.pool = Some("combine_p1_p2".to_string());
    pr1.sources = vec!["v1".to_string(), "v2".to_string()];
    pr1.card_allowance = Some(3);
    stage_or_file_proposal(&mut ledger, &pr1)?;

    let mut pr2 = ProposalRequest::ask(&goal_id, "build", "Remove the copy through the scratchpad");
    pr2.pool = Some("scratch_align".to_string());
    pr2.price = Some("c1".to_string());
    pr2.sources = vec!["c1".to_string()];
    pr2.card_allowance = Some(4);
    stage_or_file_proposal(&mut ledger, &pr2)?;

    let mut pr3 = ProposalRequest::target_action(&goal_id, ProposalAction::Pin, "q4");
    pr3.sources = vec!["c1".to_string()];
    pr3.statement = Some("Its size was measured recently".to_string());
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
- We build on b1, confirmed by the owner. The instrument was checked on 14 points [x1].
- Fetching early gave +0.68 [v2]. Nobody had asked for it: it came from [l2], see [c4].
- Cache tiling gave +0.42 [v1], the lane shuffle +0.31 [v3].
- The most there is still to win: +0.94, in the copy through the scratchpad [c1].
";
    let digest_body = "\
Three gains hold on b1, each measured apart:
- Cache tiling: +0.42 [v1]
- Early fetch: +0.68 [v2]
- SIMD lane shuffle: +0.31 [v3]
The biggest one was a surprise [l2]: fetching early gave more than tiling ever could, and may go well with [v1].
Three proposals wait for your word: [pr1], [pr2] and [pr3]. Nothing was filed without you.";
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
/// validation), and optionally stages a proposal when the owner asks to
/// propose or explore a direction.
#[derive(Debug, Default)]
pub struct DemoStrategistRunner;

impl StrategistSessionRunner for DemoStrategistRunner {
    fn run_session(
        &self,
        ctx: &StrategistSessionContext,
    ) -> hx_bench::common::Result<StrategistSessionResponse> {
        let prompt = ctx.owner_prompt.as_deref().unwrap_or("Where do we stand?");
        let lower = prompt.to_ascii_lowercase();

        let mut reply_lines = Vec::new();
        let mut nb_lines = vec![format!("# Strategist Notebook ({})", ctx.goal_id)];

        if let Some(base) = ctx.snapshot.bases.last() {
            reply_lines.push(format!("We build on version {}.", base.id));
            nb_lines.push(format!("- We build on version {}.", base.id));
        }

        if let Some(v) = ctx.snapshot.verdicts.last() {
            let found = match v.outcome.as_str() {
                "accepted" => format!("a real gain of {:+.2}", v.mean),
                "worse" => format!("a real loss of {:.2}", v.mean.abs()),
                _ => "no gain that we could tell".to_string(),
            };
            reply_lines.push(format!("The last result is {found} [{}].", v.id));
            nb_lines.push(format!("- Last result: {found} [{}].", v.id));
        }

        let outcomes = &ctx.snapshot.leg_outcomes;
        let surprise = outcomes
            .iter()
            .find(|l| l.unsteered && !l.surprises.is_empty());
        if let Some(leg) = surprise {
            reply_lines.push(format!(
                "One leg that worked without my hints found a surprise [{}].",
                leg.leg_id
            ));
        }

        let prices = ctx.snapshot.claims.iter();
        let most = prices
            .filter(|c| c.kind == "price" && !c.stale)
            .filter_map(|c| Some((c.value?, c)))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((value, price)) = most {
            let line = format!(
                "The largest pool is {}, at most {value:+.2} [{}].",
                plain(price.pool.as_deref().unwrap_or("not named")),
                price.id
            );
            nb_lines.push(format!("- {line}"));
            reply_lines.push(line);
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
                "I propose to send {question_kind} questions to {target_label} ({}). It waits for your word, and the free lane is left out.",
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
                "I propose to measure what is left of the tail latency. It waits for your word."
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
                reply_lines.push(format!("These wait for your word: {}.", tags.join(", ")));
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

/// Answers a debrief in the demo with what the leg handed in, and says that it is a stand-in.
pub struct DemoDebriefRunner {
    reply: String,
}

impl DemoDebriefRunner {
    pub fn for_leg(home: &Path, leg: &str) -> Self {
        let wrote = crate::data::load_leg_detail(home, leg)
            .ok()
            .and_then(|d| d.result)
            .map(|r| r.summary)
            .filter(|s| !s.is_empty());
        let reply = match wrote {
            Some(summary) => {
                format!("I am a stand-in, not {leg}. What it handed in says: {summary}")
            }
            None => format!("I am a stand-in, not {leg}. It handed nothing in."),
        };
        Self { reply }
    }
}

impl DebriefProviderRunner for DemoDebriefRunner {
    fn supports_resume(&self, _provider: &str) -> bool {
        true
    }

    fn run_debrief_session(
        &self,
        _ctx: &DebriefLaunchContext,
        owner_turns: &[DebriefTurn],
    ) -> hx_bench::common::Result<DebriefSessionOutput> {
        Ok(DebriefSessionOutput {
            responses: vec![self.reply.clone(); owner_turns.len()],
            quota_delta: Some(0.001),
            duration_minutes: owner_turns.iter().map(|t| t.duration_minutes).sum(),
        })
    }
}

/// Moves the demo on: the plans are used a little more, and the story takes its next step.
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

    Ok(play_beat(&mut ledger, tick_count)?.to_string())
}

/// What happens next in the demo: a leg ends and is sealed, the judge rules, a free leg starts,
/// and finds something nobody asked for.
fn play_beat(ledger: &mut Ledger, beat: u64) -> TuiResult<&'static str> {
    Ok(match beat {
        0 => {
            end_leg(
                ledger,
                4,
                "Copies between stages are gone once the pad starts on a cache line.",
                &[],
            )?;
            "l4 has ended. Its result is sealed until the judge has ruled"
        }
        1 => {
            rule(ledger, 4, 0.58, 0.07)?;
            "The judge has ruled on l4"
        }
        2 => {
            ledger.append(
                "question.created",
                "supervisor",
                json!({
                    "id": "q40", "kind": "build", "statement": "Anything that shortens the first call",
                    "pool": "warm_start", "class": "private", "origin": "standing", "unsteered": true,
                    "card_allowance": 3, "goal": "g1", "base": "b1",
                }),
            )?;
            let brief = ledger.store_blob(
                b"# Brief for l40\n\nThe free lane: no hint from the strategist, any idea will do.\n",
            )?;
            ledger.append(
                "leg.started",
                "runner",
                json!({
                    "id": "l40", "question": "q40", "purpose": "work", "family": "gemini",
                    "provider": "agy", "model": "gemini-2.5-pro", "tool_version": "demo-1.0",
                    "base": "b1", "commit": "a1b2c3d4e5f60001", "brief": brief, "session": "sess-l40",
                }),
            )?;
            ledger.append(
                "leg.changed",
                "runner",
                json!({"id": "l40", "state": "running", "commit": "a1b2c3d4e5f61040"}),
            )?;
            "l40 starts in the free lane, on warm start"
        }
        3 => {
            let surprise = "The first call was slow because of page faults, not of the cold cache.";
            end_leg(
                ledger,
                40,
                "Touching the pages in advance is enough.",
                &[surprise],
            )?;
            "l40 has ended. Its result is sealed until the judge has ruled"
        }
        4 => {
            rule(ledger, 40, 0.71, 0.08)?;
            "The judge has ruled on l40, and nobody had steered it there"
        }
        _ => "Quiet: the plans are used a little more",
    })
}

fn end_leg(ledger: &mut Ledger, n: u32, summary: &str, surprises: &[&str]) -> TuiResult<()> {
    let commit = format!("a1b2c3d4e5f61{n:03}");
    let built = sha256_hex(format!("art-l{n}").as_bytes());
    let result = ledger.store_blob(
        json!({
            "answer": "improved", "summary": summary, "evidence": [], "cards": [],
            "surprises": surprises, "unfinished": "",
        })
        .to_string()
        .as_bytes(),
    )?;
    ledger.append(
        "artifact.built",
        "bench",
        json!({
            "hash": built, "commit": commit, "use": "candidate", "exact": true,
            "toolchain": "rustc 1.100.1", "flags": "-O3",
        }),
    )?;
    ledger.append(
        "series.opened",
        "bench",
        json!({
            "id": format!("s{n}"), "use": "candidate", "question": format!("q{n}"),
            "leg": format!("l{n}"), "base": "b1",
            "base_artifact": sha256_hex(b"demo-base-artifact-v1"), "artifact": built,
            "evaluator_id": "eval-1", "protocol_version": 1,
            "judge_lock": sha256_hex(b"demo-judge-lock-v1"),
        }),
    )?;
    ledger.append(
        "leg.ended",
        "runner",
        json!({
            "id": format!("l{n}"), "state": "closed", "end_class": "OK", "commit": commit,
            "result": result, "agent_seconds": 4980.0,
        }),
    )?;
    Ok(())
}

fn rule(ledger: &mut Ledger, n: u32, mean: f64, se: f64) -> TuiResult<()> {
    ledger.append(
        "verdict.recorded",
        "bench",
        json!({
            "id": format!("v{n}"), "series": format!("s{n}"), "outcome": "accepted",
            "mean": mean, "se": se, "jobs_used": 4, "jobs": ["j1", "j2", "j3", "j4"],
            "plan": {"min_effect": 0.15, "alpha": 0.05}, "protocol_version": 1,
            "judge_lock": sha256_hex(b"demo-judge-lock-v1"), "origin": "measured", "rung": "local",
        }),
    )?;
    ledger.append(
        "question.changed",
        "supervisor",
        json!({"id": format!("q{n}"), "state": "closed"}),
    )?;
    Ok(())
}
