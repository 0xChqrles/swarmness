//! M7 Wave 1 core tests: multi-account subscription pools (D65), fleet resource dial &
//! pure deterministic usage-driven smart routing (D66), D62 unsteered-lane exemption,
//! and strategist `route` proposals (D67).

use hx_core::{
    accept_proposal, compute_slot_clearance, list_configured_provider_slots,
    list_effective_provider_slots, list_proposals, list_provider_slots, list_routing_rules,
    load_fleet_config, record_charter, remove_provider_slot, remove_routing_rule,
    select_slot_for_task, set_fleet_config, set_slot_enabled, set_slot_share_pct,
    set_strategist_enabled, set_strategist_mode, slot_overflow_attested_off,
    stage_or_file_proposal, upsert_provider_slot, upsert_routing_rule, FleetResourceConfig, Ledger,
    PrivacyClass, ProposalAction, ProposalKind, ProposalOutcome, ProposalRequest, ProviderSlot,
    RouteDecisionMode, RouteFallback, RouteTaskRequest, RoutingRule, SlotRuntimeState,
    StrategistMode, DEFAULT_SLOT_SHARE_PCT,
};
use serde_json::json;
use tempfile::TempDir;

fn open_temp_ledger() -> (TempDir, Ledger) {
    let dir = TempDir::new().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("open ledger");
    (dir, ledger)
}

fn record_sample_charter(ledger: &mut Ledger, goal_id: &str, class: &str) {
    let toml_str = format!(
        r#"
[goal]
statement = "Optimize core throughput on goal {goal_id}."
class = "{class}"
horizon = "2027-09-01"

[done]
text = "Beat baseline by 10% with verified reproducibility."

[budget]
quota_share = {{ claude = 0.5, codex = 0.5, agy = 0.2 }}
owner_minutes_per_week = 30
strategist_share = 0.05
money = 0

[strategist]
enabled = true
mode = "propose"
"#
    );
    record_charter(ledger, goal_id, &toml_str, "owner").expect("record charter");
}

fn make_slot(
    slot_id: &str,
    vendor: &str,
    model: Option<&str>,
    share_pct: f64,
    max_concurrent: u32,
) -> ProviderSlot {
    let mut s = ProviderSlot::new(slot_id, vendor).expect("valid slot");
    s.model = model.map(ToString::to_string);
    s.share_pct = share_pct;
    s.max_concurrent = max_concurrent;
    s
}

fn make_runtime(
    slot: ProviderSlot,
    used_fraction: f64,
    seconds_until_reset: Option<i64>,
    window_duration_secs: Option<i64>,
) -> SlotRuntimeState {
    SlotRuntimeState {
        slot,
        attested_overflow_off: true,
        clearance: PrivacyClass::Private,
        used_fraction,
        seconds_until_reset,
        window_duration_secs,
        active_legs: 0,
        throttled_or_closed: false,
        yield_weight: None,
    }
}

#[test]
fn m7_slot_crud_validation_fallback_and_sqlite_rebuild_parity() {
    let (dir, mut ledger) = open_temp_ledger();

    // 1. Fresh ledger: no configured slots, effective fallback returns 3 default slots at 85.0%.
    assert!(list_configured_provider_slots(&ledger).unwrap().is_empty());
    let defaults = list_provider_slots(&ledger).unwrap();
    assert_eq!(defaults.len(), 3);
    let ids: Vec<&str> = defaults.iter().map(|s| s.slot_id.as_str()).collect();
    assert_eq!(ids, vec!["agy:default", "claude:default", "codex:default"]);
    for s in &defaults {
        assert_eq!(s.share_pct, DEFAULT_SLOT_SHARE_PCT);
        assert!((s.effective_reserve() - 0.15).abs() < 1e-12);
        assert!(s.enabled);
        assert_eq!(s.max_concurrent, 1);
    }
    assert_eq!(list_effective_provider_slots(&ledger).unwrap(), defaults);

    // 2. Non-owner mutation must be refused.
    let mut s1 = make_slot("claude:1", "claude", Some("claude-opus-4-6"), 80.0, 2);
    s1.profile_dir = Some("/var/lib/hx/profiles/claude-1".to_string());
    assert!(upsert_provider_slot(&mut ledger, &s1, "runner").is_err());

    // 3. Validation failures: bad slot_id, bad vendor, family mismatch, share out of range, secrets.
    let mut bad_id = s1.clone();
    bad_id.slot_id = "Claude Upper!".to_string();
    assert!(upsert_provider_slot(&mut ledger, &bad_id, "owner").is_err());

    let mut bad_vendor = s1.clone();
    bad_vendor.vendor = "mystery".to_string();
    assert!(upsert_provider_slot(&mut ledger, &bad_vendor, "owner").is_err());

    let mut bad_family = s1.clone();
    bad_family.family = "gpt".to_string();
    assert!(upsert_provider_slot(&mut ledger, &bad_family, "owner").is_err());

    for bad_share in [-0.01, 100.01, f64::NAN, f64::INFINITY] {
        let mut bs = s1.clone();
        bs.share_pct = bad_share;
        assert!(upsert_provider_slot(&mut ledger, &bs, "owner").is_err());
    }

    let mut zero_conc = s1.clone();
    zero_conc.max_concurrent = 0;
    assert!(upsert_provider_slot(&mut ledger, &zero_conc, "owner").is_err());

    let mut secret_model = s1.clone();
    secret_model.model = Some("sk-ant-api03-secretvalue123456".to_string());
    assert!(upsert_provider_slot(&mut ledger, &secret_model, "owner").is_err());

    let mut secret_profile = s1.clone();
    secret_profile.profile_dir = Some("/tmp/OPENAI_API_KEY=abc".to_string());
    assert!(upsert_provider_slot(&mut ledger, &secret_profile, "owner").is_err());

    // 4. Valid CRUD: upsert multiple slots, share update, disable, remove.
    let s2 = make_slot("claude:2", "claude", Some("claude-sonnet-4-6"), 50.0, 1);
    let s3 = make_slot("codex:main", "codex", Some("gpt-5.4"), 90.0, 2);
    upsert_provider_slot(&mut ledger, &s1, "owner").unwrap();
    upsert_provider_slot(&mut ledger, &s2, "owner").unwrap();
    upsert_provider_slot(&mut ledger, &s3, "owner").unwrap();

    set_slot_share_pct(&mut ledger, "claude:2", 35.0, "owner").unwrap();
    assert!(set_slot_share_pct(&mut ledger, "claude:2", 120.0, "owner").is_err());
    set_slot_enabled(&mut ledger, "codex:main", false, "owner").unwrap();
    remove_provider_slot(&mut ledger, "claude:1", "owner").unwrap();
    assert!(remove_provider_slot(&mut ledger, "claude:1", "owner").is_err());

    // Fleet config CRUD + validation.
    assert_eq!(
        load_fleet_config(&ledger).unwrap(),
        FleetResourceConfig::default()
    );
    assert!(set_fleet_config(
        &mut ledger,
        &FleetResourceConfig {
            max_total_legs: 0,
            auto_balance: true,
        },
        "owner"
    )
    .is_err());
    let custom_fleet = FleetResourceConfig {
        max_total_legs: 5,
        auto_balance: true,
    };
    set_fleet_config(&mut ledger, &custom_fleet, "owner").unwrap();

    // Routing rule CRUD.
    let rule = RoutingRule {
        rule_id: "build-claude".to_string(),
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: Some("kernel".to_string()),
        preferred_slot: Some("claude:2".to_string()),
        preferred_family: None,
        preferred_model: None,
        fallback: RouteFallback::Auto,
        enabled: true,
        note: Some("prefer secondary claude slot for kernel builds".to_string()),
    };
    upsert_routing_rule(&mut ledger, &rule, "owner").unwrap();

    let slots_before = list_provider_slots(&ledger).unwrap();
    let rules_before = list_routing_rules(&ledger).unwrap();
    let fleet_before = load_fleet_config(&ledger).unwrap();
    assert_eq!(slots_before.len(), 2);
    assert_eq!(slots_before[0].slot_id, "claude:2");
    assert!((slots_before[0].share_pct - 35.0).abs() < 1e-12);
    assert_eq!(slots_before[1].slot_id, "codex:main");
    assert!(!slots_before[1].enabled);
    assert_eq!(rules_before, vec![rule.clone()]);
    assert_eq!(fleet_before, custom_fleet);

    // 5. SQLite rebuild parity: rebuild from events.jsonl and reopen from disk.
    let report = ledger.rebuild().unwrap();
    assert!(report.events_replayed > 0);
    drop(ledger);

    let reopened = Ledger::open(dir.path()).unwrap();
    assert_eq!(list_provider_slots(&reopened).unwrap(), slots_before);
    assert_eq!(list_routing_rules(&reopened).unwrap(), rules_before);
    assert_eq!(load_fleet_config(&reopened).unwrap(), fleet_before);

    // Removing routing rule persists across rebuild too.
    let mut reopened = reopened;
    remove_routing_rule(&mut reopened, "build-claude", "owner").unwrap();
    assert!(list_routing_rules(&reopened).unwrap().is_empty());
    reopened.rebuild().unwrap();
    assert!(list_routing_rules(&reopened).unwrap().is_empty());
}

#[test]
fn m7_per_slot_attestation_fails_closed_for_named_slots() {
    let (_dir, mut ledger) = open_temp_ledger();

    // Record vendor-level attestations for `claude`.
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "overflow", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "training_switch", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "clearance", "value": "private"}),
        )
        .unwrap();

    // Default slot inherits vendor-level attestations cleanly.
    let default_claude = ProviderSlot::default_for_vendor("claude").unwrap();
    assert!(slot_overflow_attested_off(&ledger, &default_claude).unwrap());
    assert_eq!(
        compute_slot_clearance(&ledger, &default_claude)
            .unwrap()
            .clearance,
        PrivacyClass::Private
    );

    // Explicit named slot `claude:2` FAILS CLOSED until attested individually (D30, D36, D65).
    let named_claude = make_slot("claude:2", "claude", None, 85.0, 1);
    assert!(!slot_overflow_attested_off(&ledger, &named_claude).unwrap());
    assert_eq!(
        compute_slot_clearance(&ledger, &named_claude)
            .unwrap()
            .clearance,
        PrivacyClass::Open
    );

    // Attest `claude:2` individually.
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude:2", "subject": "overflow", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude:2", "subject": "training_switch", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude:2", "subject": "clearance", "value": "private"}),
        )
        .unwrap();

    assert!(slot_overflow_attested_off(&ledger, &named_claude).unwrap());
    assert_eq!(
        compute_slot_clearance(&ledger, &named_claude)
            .unwrap()
            .clearance,
        PrivacyClass::Private
    );
}

#[test]
fn m7_hard_constraints_reject_ineligible_slots() {
    let mut disabled = make_runtime(
        make_slot("claude:disabled", "claude", None, 85.0, 2),
        0.1,
        None,
        None,
    );
    disabled.slot.enabled = false;

    let share_zero = make_runtime(
        make_slot("claude:zero", "claude", None, 0.0, 2),
        0.0,
        None,
        None,
    );

    let mut no_overflow = make_runtime(
        make_slot("claude:overflow", "claude", None, 85.0, 2),
        0.1,
        None,
        None,
    );
    no_overflow.attested_overflow_off = false;

    let mut open_only = make_runtime(make_slot("agy:open", "agy", None, 85.0, 2), 0.1, None, None);
    open_only.clearance = PrivacyClass::Open;

    let mut throttled = make_runtime(
        make_slot("codex:throttled", "codex", None, 85.0, 2),
        0.1,
        None,
        None,
    );
    throttled.throttled_or_closed = true;

    let mut busy = make_runtime(
        make_slot("codex:busy", "codex", None, 85.0, 1),
        0.1,
        None,
        None,
    );
    busy.active_legs = 1;

    let exhausted = make_runtime(
        make_slot("claude:full", "claude", None, 50.0, 2),
        0.50,
        None,
        None,
    );

    let excluded_gpt = make_runtime(
        make_slot("codex:excl", "codex", None, 85.0, 2),
        0.1,
        None,
        None,
    );

    let slots = vec![
        disabled,
        share_zero,
        no_overflow,
        open_only,
        throttled,
        busy,
        exhausted,
        excluded_gpt,
    ];

    let req = RouteTaskRequest {
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: None,
        required_class: PrivacyClass::Private,
        sealed_to: None,
        unsteered: false,
        excluded_families: vec!["gpt".to_string()],
    };

    let decision = select_slot_for_task(&req, &slots, &[]);
    assert_eq!(decision.mode, RouteDecisionMode::NoEligibleSlot);
    assert!(decision.selected_slot.is_none());

    let reason_of = |id: &str| {
        decision
            .candidates
            .iter()
            .find(|c| c.slot_id == id)
            .and_then(|c| c.rejection_reason.clone())
    };
    assert_eq!(reason_of("claude:disabled").as_deref(), Some("disabled"));
    assert_eq!(reason_of("claude:zero").as_deref(), Some("share_zero"));
    assert_eq!(
        reason_of("claude:overflow").as_deref(),
        Some("overflow_not_attested_off")
    );
    assert_eq!(reason_of("agy:open").as_deref(), Some("clearance"));
    assert_eq!(
        reason_of("codex:throttled").as_deref(),
        Some("throttled_or_closed")
    );
    assert_eq!(
        reason_of("codex:busy").as_deref(),
        Some("concurrency_limit")
    );
    assert_eq!(reason_of("claude:full").as_deref(), Some("share_exhausted"));
    assert_eq!(reason_of("codex:excl").as_deref(), Some("excluded_family"));

    // Sealed-to-family check: only a private-cleared slot of the sealed family may run it.
    let claude_ok = make_runtime(
        make_slot("claude:ok", "claude", None, 85.0, 2),
        0.2,
        None,
        None,
    );
    let gpt_ok = make_runtime(
        make_slot("codex:ok", "codex", None, 85.0, 2),
        0.05,
        None,
        None,
    );
    let sealed_req = RouteTaskRequest {
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: None,
        required_class: PrivacyClass::Sealed,
        sealed_to: Some("claude".to_string()),
        unsteered: false,
        excluded_families: vec![],
    };
    let d_sealed = select_slot_for_task(&sealed_req, &[gpt_ok, claude_ok], &[]);
    assert_eq!(d_sealed.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_sealed.selected_slot.as_deref(), Some("claude:ok"));
}

#[test]
fn m7_usage_auto_balance_headroom_urgency_yield_and_determinism() {
    let week = 7 * 86_400;

    // 1. Highest relative remaining headroom wins (`share_pct`-aware!).
    // claude:a -> share 100%, used 0.20 => remaining ratio 0.80
    // codex:b  -> share 50%,  used 0.20 => remaining ratio 0.60
    let a = make_runtime(
        make_slot("claude:a", "claude", None, 100.0, 1),
        0.20,
        Some(week / 2),
        Some(week),
    );
    let b = make_runtime(
        make_slot("codex:b", "codex", None, 50.0, 1),
        0.20,
        Some(week / 2),
        Some(week),
    );
    let req = RouteTaskRequest {
        goal: Some("g1".to_string()),
        question_kind: "account".to_string(),
        tag: None,
        required_class: PrivacyClass::Private,
        sealed_to: None,
        unsteered: false,
        excluded_families: vec![],
    };
    let d1 = select_slot_for_task(&req, &[b.clone(), a.clone()], &[]);
    assert_eq!(d1.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d1.selected_slot.as_deref(), Some("claude:a"));

    // 2. Expiring-window urgency: same headroom (70%), slot resetting in 1h beats slot resetting in 5d!
    let fresh_win = make_runtime(
        make_slot("claude:fresh", "claude", None, 100.0, 1),
        0.30,
        Some(5 * 86_400),
        Some(week),
    );
    let expiring_win = make_runtime(
        make_slot("codex:expiring", "codex", None, 100.0, 1),
        0.30,
        Some(3_600),
        Some(week),
    );
    let d2 = select_slot_for_task(&req, &[fresh_win.clone(), expiring_win.clone()], &[]);
    assert_eq!(d2.selected_slot.as_deref(), Some("codex:expiring"));
    // Shuffled input produces byte-identical decision!
    let d2_rev = select_slot_for_task(&req, &[expiring_win, fresh_win], &[]);
    assert_eq!(d2, d2_rev);

    // 3. Almost-exhausted expiring slot does NOT beat a slot with large headroom.
    let almost_empty_expiring = make_runtime(
        make_slot("codex:low", "codex", None, 100.0, 1),
        0.90, // 10% remaining, max +20% boost -> 0.12
        Some(600),
        Some(week),
    );
    let plenty_fresh = make_runtime(
        make_slot("claude:plenty", "claude", None, 100.0, 1),
        0.20, // 80% remaining -> 0.80+
        Some(6 * 86_400),
        Some(week),
    );
    let d3 = select_slot_for_task(&req, &[almost_empty_expiring, plenty_fresh], &[]);
    assert_eq!(d3.selected_slot.as_deref(), Some("claude:plenty"));

    // 4. Exact tie breaks deterministically by `slot_id` ascending.
    let tie_z = make_runtime(
        make_slot("codex:z", "codex", None, 85.0, 1),
        0.25,
        None,
        None,
    );
    let tie_a = make_runtime(
        make_slot("claude:a", "claude", None, 85.0, 1),
        0.25,
        None,
        None,
    );
    let d_tie = select_slot_for_task(&req, &[tie_z.clone(), tie_a.clone()], &[]);
    assert_eq!(d_tie.selected_slot.as_deref(), Some("claude:a"));

    // 5. Optional D27 yield weight gently favors higher-yield slot on equal headroom.
    let mut tie_z_high_yield = tie_z;
    tie_z_high_yield.yield_weight = Some(1.3);
    let mut tie_a_base_yield = tie_a;
    tie_a_base_yield.yield_weight = Some(1.0);
    let d_yield = select_slot_for_task(&req, &[tie_a_base_yield, tie_z_high_yield], &[]);
    assert_eq!(d_yield.selected_slot.as_deref(), Some("codex:z"));
}

#[test]
fn m7_explicit_rules_specificity_fallbacks_and_d62_unsteered_exemption() {
    let claude_low = make_runtime(
        make_slot("claude:1", "claude", Some("claude-opus-4-6"), 85.0, 1),
        0.55,
        None,
        None,
    );
    let codex_high = make_runtime(
        make_slot("codex:1", "codex", Some("gpt-5.4"), 85.0, 1),
        0.10,
        None,
        None,
    );
    let agy_mid = make_runtime(
        make_slot("agy:1", "agy", Some("gemini-3.1-pro"), 85.0, 1),
        0.20,
        None,
        None,
    );

    // Specificity rules: goal+kind+tag > goal+kind > kind+tag > kind.
    let rule_kind = RoutingRule {
        rule_id: "r-kind".to_string(),
        goal: None,
        question_kind: "build".to_string(),
        tag: None,
        preferred_slot: None,
        preferred_family: Some("gemini".to_string()),
        preferred_model: None,
        fallback: RouteFallback::Auto,
        enabled: true,
        note: None,
    };
    let rule_kind_tag = RoutingRule {
        rule_id: "r-kind-tag".to_string(),
        goal: None,
        question_kind: "build".to_string(),
        tag: Some("cuda".to_string()),
        preferred_slot: None,
        preferred_family: Some("gpt".to_string()),
        preferred_model: None,
        fallback: RouteFallback::Auto,
        enabled: true,
        note: None,
    };
    let rule_goal_kind = RoutingRule {
        rule_id: "r-goal-kind".to_string(),
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: None,
        preferred_slot: Some("claude:1".to_string()),
        preferred_family: None,
        preferred_model: None,
        fallback: RouteFallback::Wait,
        enabled: true,
        note: None,
    };
    let rule_goal_kind_tag = RoutingRule {
        rule_id: "r-goal-kind-tag".to_string(),
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: Some("cuda".to_string()),
        preferred_slot: None,
        preferred_family: None,
        preferred_model: Some("gemini-3.1-pro".to_string()),
        fallback: RouteFallback::Wait,
        enabled: true,
        note: None,
    };

    let rules = vec![
        rule_kind,
        rule_kind_tag,
        rule_goal_kind.clone(),
        rule_goal_kind_tag,
    ];
    let slots = vec![claude_low.clone(), codex_high.clone(), agy_mid.clone()];

    // goal+kind+tag wins over goal+kind, kind+tag, and kind.
    let req_gkt = RouteTaskRequest {
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: Some("cuda".to_string()),
        required_class: PrivacyClass::Private,
        sealed_to: None,
        unsteered: false,
        excluded_families: vec![],
    };
    let d_gkt = select_slot_for_task(&req_gkt, &slots, &rules);
    assert_eq!(d_gkt.mode, RouteDecisionMode::ExplicitRule);
    assert_eq!(d_gkt.matched_rule_id.as_deref(), Some("r-goal-kind-tag"));
    assert_eq!(d_gkt.selected_slot.as_deref(), Some("agy:1"));

    // goal+kind wins when tag does not match.
    let req_gk = RouteTaskRequest {
        tag: None,
        ..req_gkt.clone()
    };
    let d_gk = select_slot_for_task(&req_gk, &slots, &rules);
    assert_eq!(d_gk.mode, RouteDecisionMode::ExplicitRule);
    assert_eq!(d_gk.matched_rule_id.as_deref(), Some("r-goal-kind"));
    assert_eq!(d_gk.selected_slot.as_deref(), Some("claude:1"));

    // When preferred slot `claude:1` is exhausted:
    // - `fallback = Wait` returns WaitingForPreferred.
    let mut claude_exhausted = claude_low.clone();
    claude_exhausted.used_fraction = 0.85;
    let d_wait = select_slot_for_task(
        &req_gk,
        &[claude_exhausted.clone(), codex_high.clone()],
        std::slice::from_ref(&rule_goal_kind),
    );
    assert_eq!(d_wait.mode, RouteDecisionMode::WaitingForPreferred);
    assert!(d_wait.selected_slot.is_none());
    assert_eq!(d_wait.matched_rule_id.as_deref(), Some("r-goal-kind"));

    // - `fallback = Auto` falls through cleanly to usage-driven auto-balance (`codex:1`).
    let mut rule_auto = rule_goal_kind.clone();
    rule_auto.fallback = RouteFallback::Auto;
    let d_auto = select_slot_for_task(
        &req_gk,
        &[claude_exhausted.clone(), codex_high.clone()],
        &[rule_auto],
    );
    assert_eq!(d_auto.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_auto.selected_slot.as_deref(), Some("codex:1"));

    // D62 UNSTEERED LANE EXEMPTION:
    // Even with an active `fallback = Wait` rule pinning `g1/build` to `claude:1`,
    // `unsteered == true` bypasses all explicit rules and picks highest-headroom `codex:1`!
    let req_unsteered = RouteTaskRequest {
        unsteered: true,
        ..req_gk.clone()
    };
    let d_unsteered_live = select_slot_for_task(
        &req_unsteered,
        &[claude_low, codex_high.clone()],
        std::slice::from_ref(&rule_goal_kind),
    );
    assert_eq!(d_unsteered_live.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_unsteered_live.selected_slot.as_deref(), Some("codex:1"));
    assert!(d_unsteered_live.matched_rule_id.is_none());

    let d_unsteered_exhausted = select_slot_for_task(
        &req_unsteered,
        &[claude_exhausted, codex_high],
        &[rule_goal_kind],
    );
    assert_eq!(
        d_unsteered_exhausted.mode,
        RouteDecisionMode::UsageAutoBalance
    );
    assert_eq!(
        d_unsteered_exhausted.selected_slot.as_deref(),
        Some("codex:1")
    );
    assert!(d_unsteered_exhausted.matched_rule_id.is_none());
}

#[test]
fn m7_strategist_route_proposal_stages_even_in_file_mode_and_activates_on_owner_accept() {
    let (dir, mut ledger) = open_temp_ledger();
    record_sample_charter(&mut ledger, "g1", "private");
    set_strategist_enabled(&mut ledger, "g1", true, "owner").unwrap();
    // Switch goal to `file` mode: `route` proposals MUST STILL stage (D67)!
    set_strategist_mode(&mut ledger, "g1", StrategistMode::File, "owner").unwrap();

    // Verify ProposalKind alias equals ProposalAction.
    assert_eq!(ProposalKind::Route, ProposalAction::Route);
    assert_eq!(ProposalKind::Route.as_str(), "route");
    assert_eq!(ProposalKind::parse("route").unwrap(), ProposalKind::Route);

    // D62: route proposal targeting unsteered lane is refused immediately.
    let mut bad_unsteered = ProposalRequest::route(
        "g1",
        "build",
        Some("claude:1".to_string()),
        None,
        None,
        RouteFallback::Wait,
        None,
    );
    bad_unsteered.target_unsteered = true;
    let err = stage_or_file_proposal(&mut ledger, &bad_unsteered)
        .unwrap_err()
        .to_string();
    assert!(err.contains("unsteered_lane"), "unexpected err: {err}");

    // D61: method prose is refused on route proposals too.
    let mut bad_method = ProposalRequest::route(
        "g1",
        "build",
        Some("claude:1".to_string()),
        None,
        None,
        RouteFallback::Auto,
        None,
    );
    bad_method.method = Some("Use loop unrolling".to_string());
    assert!(stage_or_file_proposal(&mut ledger, &bad_method)
        .unwrap_err()
        .to_string()
        .contains("method_prose_forbidden"));

    // Valid route proposal in `file` mode MUST stage (never silently mutate routing rules!).
    let route_req = ProposalRequest::route(
        "g1",
        "build",
        Some("claude:1".to_string()),
        Some("claude".to_string()),
        Some("claude-opus-4-6".to_string()),
        RouteFallback::Wait,
        Some("perf".to_string()),
    )
    .with_route_note("measured 2.1x higher yield on perf builds");

    let outcome = stage_or_file_proposal(&mut ledger, &route_req).unwrap();
    let proposal_id = match outcome {
        ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
        ProposalOutcome::Filed { .. } => {
            panic!("route proposals must ALWAYS stage for owner confirmation, even in file mode!")
        }
    };

    // Routing rules are still empty before owner accepts!
    assert!(list_routing_rules(&ledger).unwrap().is_empty());

    // Non-owner cannot accept!
    assert!(accept_proposal(&mut ledger, &proposal_id, "runner").is_err());

    // Owner accepts -> persists RoutingRule via `control.changed` and records `rule_id`.
    let accepted = accept_proposal(&mut ledger, &proposal_id, "owner").unwrap();
    assert_eq!(accepted.action, ProposalKind::Route);
    let rule_id = accepted.rule_id.clone().expect("rule_id recorded");
    assert_eq!(accepted.question_id, rule_id);
    assert!(rule_id.starts_with("rr"), "got rule_id={rule_id}");

    let props = list_proposals(&ledger, Some("g1"), Some("accepted")).unwrap();
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].id, proposal_id);
    assert_eq!(props[0].action, "route");

    let rules = list_routing_rules(&ledger).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].rule_id, rule_id);
    assert_eq!(rules[0].goal.as_deref(), Some("g1"));
    assert_eq!(rules[0].question_kind, "build");
    assert_eq!(rules[0].tag.as_deref(), Some("perf"));
    assert_eq!(rules[0].preferred_slot.as_deref(), Some("claude:1"));
    assert_eq!(rules[0].preferred_family.as_deref(), Some("claude"));
    assert_eq!(rules[0].preferred_model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(rules[0].fallback, RouteFallback::Wait);
    assert!(rules[0].enabled);

    // Feed persisted rule directly into `select_slot_for_task`.
    let slots = vec![
        make_runtime(
            make_slot("claude:1", "claude", Some("claude-opus-4-6"), 85.0, 2),
            0.50,
            None,
            None,
        ),
        make_runtime(
            make_slot("codex:1", "codex", Some("gpt-5.4"), 85.0, 2),
            0.05,
            None,
            None,
        ),
    ];

    // Steered task on g1/build/perf routes to claude:1 via ExplicitRule!
    let steered_req = RouteTaskRequest {
        goal: Some("g1".to_string()),
        question_kind: "build".to_string(),
        tag: Some("perf".to_string()),
        required_class: PrivacyClass::Private,
        sealed_to: None,
        unsteered: false,
        excluded_families: vec![],
    };
    let d_steered = select_slot_for_task(&steered_req, &slots, &rules);
    assert_eq!(d_steered.mode, RouteDecisionMode::ExplicitRule);
    assert_eq!(d_steered.matched_rule_id.as_deref(), Some(rule_id.as_str()));
    assert_eq!(d_steered.selected_slot.as_deref(), Some("claude:1"));

    // Unsteered task on the exact same goal/kind/tag MUST stay exempt (D62) and pick codex:1!
    let unsteered_req = RouteTaskRequest {
        unsteered: true,
        ..steered_req.clone()
    };
    let d_unsteered = select_slot_for_task(&unsteered_req, &slots, &rules);
    assert_eq!(d_unsteered.mode, RouteDecisionMode::UsageAutoBalance);
    assert!(d_unsteered.matched_rule_id.is_none());
    assert_eq!(d_unsteered.selected_slot.as_deref(), Some("codex:1"));

    // Different goal `g2` is not affected by `g1`'s strategist routing rule.
    let other_goal_req = RouteTaskRequest {
        goal: Some("g2".to_string()),
        ..steered_req
    };
    let d_other = select_slot_for_task(&other_goal_req, &slots, &rules);
    assert_eq!(d_other.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_other.selected_slot.as_deref(), Some("codex:1"));

    // Rebuild & reopen from disk: `route` proposal, persisted rule, and `rr` ID counter stay intact!
    ledger.rebuild().unwrap();
    drop(ledger);
    let reopened = Ledger::open(dir.path()).unwrap();
    assert_eq!(list_routing_rules(&reopened).unwrap(), rules);
    let next_rr = reopened.next_id("rr").unwrap();
    assert_ne!(
        next_rr, rule_id,
        "rr counter must advance past persisted rule_id after reopen"
    );
}
