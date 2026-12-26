//! Core ledger, blob store, SQLite view, pack loader/validator, fixtures loader, and shared types.

pub mod brief;
pub mod canonical;
pub mod charter;
pub mod done;
pub mod error;
pub mod fixtures;
pub mod import;
pub mod judge_plan;
pub mod keeper;
pub mod ledger;
pub mod pack;
pub mod privacy;
pub mod reopen;
pub mod routing;
pub mod strategist;

pub use brief::{
    compile_brief, normalized_brief_hash_without_leg, validate_brief_citations,
    validate_result_json, verify_blind_pair_briefs, AccountRow, BoardEntry, BreakContext,
    BriefMode, BriefRequest, CombineContext, CombinePieceSpec, CompiledBrief, HandoffContext,
    JudgeBuildContext, JudgeBuildIssue, LegResult, LiftContext, MeasureDesignContext,
    ReopenContext, ResultCard, ACCOUNT_TEMPLATE, BREAK_TEMPLATE, BUILD_TEMPLATE, COMBINE_TEMPLATE,
    DEFAULT_CEILING_MINUTES, DEFAULT_COMPACT_MAX_FACTS, DEFAULT_LIFT_CEILING_MINUTES,
    JUDGE_BUILD_TEMPLATE, LIFT_TEMPLATE, MAX_CARDS_PER_LEG, MAX_FACT_LINES, MAX_SUMMARY_CHARS,
    MEASURE_DESIGN_TEMPLATE,
};
pub use canonical::{
    build_artifact_manifest, compute_artifact_hash, sha256_hex, to_canonical_json,
};
pub use charter::{
    amend_charter, charter_from_pack, check_goal_start_gate, close_charter, goal_for_new_question,
    goal_for_series, goal_for_work, has_goals, is_judge_frozen, load_charter, open_goals,
    parse_and_validate_charter, record_charter, validate_charter, validate_charter_for_taste_goal,
    ActionMode, Charter, CharterAction, CharterBudget, CharterDone, CharterForbidden, CharterGoal,
    CharterLimit, CharterState, CharterStrategist, DoneEvidence, DoneRule, StrategistMode, TasteOf,
    WorkGoal, DEFAULT_STRATEGIST_SHARE,
};
pub use done::{done_evidence, done_standing, DoneStanding, TypedEvidence};
pub use error::{HxCoreError, Result};
pub use fixtures::{
    find_byte_identical_pairs, load_canaries, load_fixtures_dir, load_jobs_jsonl,
    load_public_list_case, load_stream_case, load_trial_set, load_trials_jsonl, ByteIdenticalPair,
    CanarySpec, FixtureArm, FixtureJob, FixtureTrial, FixturesSummary, LoadedPublicListCase,
    LoadedStreamCase, LoadedTrialSet, PublicListItem, PublicListSnapshot, StreamCoverageGap,
    TrialSetMeta,
};
pub use import::{import_notes, DroppedRecord, ImportReport, ImportedRecord};
pub use judge_plan::{
    adopt_measurement_plan, compute_plan_cost, derive_verdict_origin, format_plans_side_by_side,
    unread_limits, validate_measurement_plan, validate_new_measurement_plan,
    verdict_permission_check, ComputedPlanCost, EvidenceOrigin, JudgeKind, JudgeLock, JudgeState,
    LockedAnchors, LockedAudit, LockedExploit, LockedFileEntry, LockedGrader, MeasurementPlan,
    MetricRung, PlanAnchors, PlanAudit, PlanBlindSpot, PlanCostDeclared, PlanDecision, PlanExploit,
    PlanHeader, PlanMetric, PlanPlanted, PlanStage, PlanTripwire, StageCost, StagePart, StageType,
    ValidatedPlan, VerdictAction, VerdictMarks, EXPECTED_JOBS_PER_VERDICT,
};
pub use ledger::{
    EventRecord, Ledger, RebuildReport, TornLineRepair, VerdictReplayMismatch, SCHEMA_VERSION,
};
pub use pack::{
    compute_judge_lock, find_disallowed_paths, find_disallowed_paths_for_leg_kind, glob_matches,
    run_pack_conformance, ActConfig, ActTypeInfo, BlindSpot, CheckStatus, ConformanceCheck,
    ConformanceReport, CountersConfig, ExportConfig, JudgeConfig, ObserveConfig, OfficialConfig,
    Pack, PackManifest, PackMeta, PackStageConfig, ProtocolConfig, StepConfig, VerdictConfig,
    ALLOWED_ACT_DOES, FORBIDDEN_ACTION_CLASSES, PROTECTED_EDITABLE_ROOTS, RESERVED_ROOT_NAMES,
};
pub use privacy::{
    change_record_class, compute_all_vendor_clearances, compute_derived_class,
    compute_vendor_clearance, effective_class_of_record, family_for_provider,
    is_claim_visible_to_leg, lift_embargo_on_question_closed, lift_embargo_on_verdict,
    provider_for_family, run_m2_t03a_random_dispatch_schedules, strictest_class,
    strictest_record_class, ClassChangeResult, DispatchGate, FilteredFacts, FilteredRuns,
    M2T03aReport, PrivacyClass, RecordClass, RunsFilter, VendorClearance, VisibleClaim,
    VisibleTrial,
};
pub use reopen::{
    check_and_file_reopens, question_of_record, reopen_context_for_question,
    DEFAULT_REOPEN_CARD_ALLOWANCE,
};
pub use routing::{
    compute_slot_clearance, default_provider_slots, list_configured_provider_slots,
    list_effective_provider_slots, list_provider_slots, list_routing_rules, load_fleet_config,
    remove_provider_slot, remove_routing_rule, select_slot_for_task, set_fleet_config,
    set_slot_enabled, set_slot_share_pct, slot_overflow_attested_off, upsert_provider_slot,
    upsert_routing_rule, validate_identifier, validate_provider_slot, validate_routing_rule,
    FleetResourceConfig, ProviderSlot, RouteDecision, RouteDecisionMode, RouteFallback,
    RouteTaskRequest, RoutingRule, SlotRuntimeState, SlotScoreBreakdown,
    DEFAULT_FLEET_MAX_TOTAL_LEGS, DEFAULT_SLOT_MAX_CONCURRENT, DEFAULT_SLOT_SHARE_PCT,
    DEFAULT_WINDOW_DURATION_SECS, FLEET_CONFIG_STATE_KEY, MAX_RESET_URGENCY_BOOST,
    ROUTING_RULE_STATE_PREFIX, SLOT_STATE_PREFIX, VALID_ROUTING_QUESTION_KINDS,
};
pub use strategist::{
    accept_proposal, build_hard_ledger_header, build_team_feed, effective_strategist_mode,
    export_filtered_ledger_for_strategist, is_question_unsteered, is_strategist_enabled,
    list_proposals, prepend_hard_ledger_header, record_strategist_notebook,
    record_strategist_notebook_with_clearance, reject_proposal, requires_unsteered_lane,
    set_strategist_enabled, set_strategist_mode, stage_or_file_proposal,
    strip_forged_header_blocks, validate_strategist_notebook,
    validate_strategist_notebook_with_clearance, AcceptedProposal, EmbargoedLegs, FeedItem,
    HardLedgerHeader, ProposalAction, ProposalKind, ProposalOutcome, ProposalRecord,
    ProposalRequest, RouteProposalSpec, SnapshotBase, SnapshotClaim, SnapshotLegOutcome,
    SnapshotNotebook, SnapshotObservation, SnapshotProposal, SnapshotQuestion, SnapshotRelation,
    SnapshotVerdict, StrategistLedgerSnapshot, TeamFeed, DEFAULT_STRATEGIST_CARD_ALLOWANCE,
    FILE_MODE_MAX_OPEN_QUEUE, FILE_MODE_MAX_PER_24H, HARD_HEADER_BEGIN, HARD_HEADER_END,
};

/// Returns the crate version string.
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_judge() {
        assert_eq!(crate_version(), hx_judge::crate_version());
    }
}
