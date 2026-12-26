//! Vendor adapters (`claude`, `codex`, `agy`, `hx-stub`), M2-01 classification fixtures,
//! M2-04 Antigravity two-process isolation harness, virtual `TestClock`, strict allow-list
//! environment builder, quota sampling & D32 pacing, and D33 failure-class state machine.

pub mod accounts;
pub mod activity;
pub mod adapter;
pub mod agy;
pub mod agy_isolation;
pub mod claude;
pub mod clock;
pub mod codex;
pub mod env;
pub mod error;
pub mod fixtures_m2;
pub mod quota;
pub mod stub;
pub mod types;

pub use adapter::{
    allocate_resume_audit_files, classify_pure, is_process_group_alive, needs_quota_probe,
    run_command_with_timeout, spawn_in_process_group, stop_child_process_group, stop_process_group,
    Adapter, ClassifyContext, ClassifyInput, DEFAULT_PROBE_TIMEOUT_MS,
};
pub use agy::{
    detect_agy_quota_jump, detect_quota_jump, ensure_no_forbidden_agy_flags,
    exceeds_agy_context_ceiling, is_gemini_pool_model, map_agy_window_name,
    parse_agy_quota_reset_duration, parse_agy_stream, parse_agy_usage_json,
    stderr_line_is_agy_soft_denial, verify_resumed_conversation_id, AgyAdapter, AgyAdapterConfig,
    AgyQuotaProbeMode, DEFAULT_AGY_CONTEXT_LIMIT_TOKENS, DEFAULT_AGY_SESSION_CEILING,
    DEFAULT_AGY_VERSION, UNLOCKED_AGY_SESSION_CEILING,
};
pub use agy_isolation::{
    run_agy_two_process_test, AgyIsolationConfig, AgyIsolationRecord, AgyIsolationTrialResult,
    DEFAULT_AGY_ISOLATION_TRIALS,
};
pub use claude::{
    ensure_no_bare_flag, extract_version_token, map_claude_window_name,
    parse_claude_limit_reset_text, parse_claude_limit_reset_text_in_tz, parse_claude_status_line,
    parse_claude_stream, parse_quota_probe_json, parse_relative_duration, ClaudeAdapter,
    ClaudeAdapterConfig, QuotaProbeMode, DEFAULT_CONTEXT_LIMIT_TOKENS,
    DEFAULT_MAX_CONCURRENT_SUBAGENTS, DEFAULT_STOP_GRACE_MS, DEFAULT_WATCHDOG_MAX_WAIT_MS,
};
pub use clock::{Clock, SystemClock, TestClock};
pub use codex::{
    ensure_no_forbidden_codex_flags, map_codex_window_name, parse_codex_limit_reset_text,
    parse_codex_rate_limits_response, parse_codex_stream, CodexAdapter, CodexAdapterConfig,
    CodexQuotaProbeMode, DEFAULT_CODEX_MAX_SUBAGENT_THREADS, DEFAULT_CODEX_VERSION,
};
pub use env::{
    is_forbidden_api_key_var, scan_env_for_api_keys, scan_process_env_for_api_keys,
    AllowListEnvBuilder, EnvConfig,
};
pub use error::{AdapterError, Result};
pub use fixtures_m2::{
    classify_fixture, m2_classification_fixtures, run_m2_t01_classification_suite,
    ClassificationFixture, ExpectedEndClass, FixtureOrigin, M2T01FixtureFailure, M2T01SuiteReport,
};
pub use quota::{
    claude_half_usage_cutoff_utc, default_window_duration, evaluate_window_pace,
    evaluate_window_pace_with_share, is_sample_plannable, reserve_from_share_pct,
    slot_headroom_score, AdapterAlert, CloseReason, CostPerPoint, FailureAction,
    LegQuotaEvaluation, LegQuotaRecord, OutsideUseRecord, ProviderRuntime, ProviderState,
    QuestionAction, QuotaPacer, QuotaPacerConfig, StartCheckInput, StartRefusal, WakeOutcome,
    WindowPaceEvaluation, WindowPaceResult, WindowSample, DEFAULT_BURST_B,
    DEFAULT_EARLY_LEG_CAP_POINTS, DEFAULT_RESERVE_Q, DEFAULT_SAMPLE_FRESHNESS_SECS,
    DEFAULT_THROTTLE_BACKOFF_MINS, DEFAULT_THROTTLE_MAX_BACKOFF_MINS,
    DEFAULT_UNKNOWN_QUOTA_BACKOFF_MINS, EARLY_LEG_COUNT_LIMIT, JUMP_ALERT_MEDIAN_MULTIPLIER,
};
pub use stub::{
    build_agy_stub_adapter, build_claude_stub_adapter, build_codex_stub_adapter,
    scenario_agy_bare_429_with_quota_left, scenario_agy_hang, scenario_agy_isolation_clean,
    scenario_agy_isolation_shared_conv_failure, scenario_agy_normal_leg,
    scenario_agy_soft_denied_exit_0, scenario_codex_clean_no_artifact, scenario_codex_hang,
    scenario_codex_normal_leg, scenario_codex_throttle_429, scenario_codex_usage_limit,
    scenario_m1_t01a_quota_with_reset, scenario_m1_t01b_quota_without_reset,
    scenario_m1_t01c_throttle_with_quota_left, scenario_m1_t01d_bare_429_large_context,
    scenario_m1_t01e_clean_exit_no_artifact, scenario_m1_t01f_silent_hang,
    scenario_m1_t01g_always_fail, scenario_m1_t01h_safeguard_refusal, scenario_m1_t01i_auth_lost,
    scenario_m1_t01j_denied_tool_exit_0, scenario_m1_t01l_version_mismatch,
    scenario_m1_t02_ignore_sigterm, scenario_normal_leg_with_write_and_ask, StubAskStep,
    StubExpect, StubPatch, StubQuotaEntry, StubScenario, StubStep, StubWriteFile,
};
pub use types::{
    Clearance, EndClass, LegCeilings, LegStartSpec, LimitWhat, NormalEvent, NormalEventKind,
    ParsedStream, PreflightOutcome, PreflightRefusalReason, ProviderKind, QuotaProbeRow,
    SessionHandle, StopReason, TokenCounts, ToolPhase, PAID_USAGE,
};
