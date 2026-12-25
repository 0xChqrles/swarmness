//! Vendor adapters (`claude`, `hx-stub`), virtual `TestClock`, strict allow-list environment
//! builder, quota sampling & D32 pacing, and D33 failure-class state machine.

pub mod adapter;
pub mod claude;
pub mod clock;
pub mod env;
pub mod error;
pub mod quota;
pub mod stub;
pub mod types;

pub use adapter::{
    classify_pure, is_process_group_alive, needs_quota_probe, spawn_in_process_group,
    stop_process_group, Adapter, ClassifyContext, ClassifyInput,
};
pub use claude::{
    ensure_no_bare_flag, extract_version_token, map_claude_window_name,
    parse_claude_limit_reset_text, parse_claude_status_line, parse_claude_stream,
    parse_quota_probe_json, parse_relative_duration, ClaudeAdapter, ClaudeAdapterConfig,
    QuotaProbeMode, DEFAULT_CONTEXT_LIMIT_TOKENS, DEFAULT_MAX_CONCURRENT_SUBAGENTS,
    DEFAULT_STOP_GRACE_MS, DEFAULT_WATCHDOG_MAX_WAIT_MS,
};
pub use clock::{Clock, SystemClock, TestClock};
pub use env::{
    is_forbidden_api_key_var, scan_env_for_api_keys, scan_process_env_for_api_keys,
    AllowListEnvBuilder, EnvConfig,
};
pub use error::{AdapterError, Result};
pub use quota::{
    claude_half_usage_cutoff_utc, default_window_duration, evaluate_window_pace,
    is_sample_plannable, AdapterAlert, CloseReason, CostPerPoint, FailureAction,
    LegQuotaEvaluation, LegQuotaRecord, OutsideUseRecord, ProviderRuntime, ProviderState,
    QuestionAction, QuotaPacer, QuotaPacerConfig, StartCheckInput, StartRefusal, WindowPaceResult,
    WindowSample, DEFAULT_BURST_B, DEFAULT_EARLY_LEG_CAP_POINTS, DEFAULT_RESERVE_Q,
    DEFAULT_SAMPLE_FRESHNESS_SECS, DEFAULT_THROTTLE_BACKOFF_MINS,
    DEFAULT_THROTTLE_MAX_BACKOFF_MINS, DEFAULT_UNKNOWN_QUOTA_BACKOFF_MINS, EARLY_LEG_COUNT_LIMIT,
    JUMP_ALERT_MEDIAN_MULTIPLIER,
};
pub use stub::{
    build_claude_stub_adapter, scenario_m1_t01a_quota_with_reset,
    scenario_m1_t01b_quota_without_reset, scenario_m1_t01c_throttle_with_quota_left,
    scenario_m1_t01d_bare_429_large_context, scenario_m1_t01e_clean_exit_no_artifact,
    scenario_m1_t01f_silent_hang, scenario_m1_t01g_always_fail, scenario_m1_t01h_safeguard_refusal,
    scenario_m1_t01i_auth_lost, scenario_m1_t01j_denied_tool_exit_0,
    scenario_m1_t01l_version_mismatch, scenario_m1_t02_ignore_sigterm,
    scenario_normal_leg_with_write_and_ask, StubAskStep, StubExpect, StubPatch, StubQuotaEntry,
    StubScenario, StubStep, StubWriteFile,
};
pub use types::{
    Clearance, EndClass, LegCeilings, LegStartSpec, LimitWhat, NormalEvent, NormalEventKind,
    ParsedStream, PreflightOutcome, PreflightRefusalReason, ProviderKind, QuotaProbeRow,
    SessionHandle, StopReason, TokenCounts, ToolPhase,
};
