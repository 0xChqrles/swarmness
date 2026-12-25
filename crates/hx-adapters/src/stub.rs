//! Stub vendor tool scenarios and adapter driver (M1-04, `06-adapters.md` §9).
//!
//! Covers every row of M1-T01a..l, M1-T02 (ignore SIGTERM), clone file writes,
//! `./ask` interactions, parked legs, and D31/quoted-limit edge cases. Never contacts
//! any network or model service.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agy::{
    AgyAdapter, AgyAdapterConfig, AgyQuotaProbeMode, DEFAULT_AGY_CONTEXT_LIMIT_TOKENS,
    DEFAULT_AGY_VERSION,
};
use crate::claude::{
    parse_timestamp_or_relative, ClaudeAdapter, ClaudeAdapterConfig, QuotaProbeMode,
};
use crate::clock::Clock;
use crate::codex::{CodexAdapter, CodexAdapterConfig, CodexQuotaProbeMode, DEFAULT_CODEX_VERSION};
use crate::env::EnvConfig;
use crate::error::{AdapterError, Result};
use crate::types::{Clearance, QuotaProbeRow};

/// One quota entry inside a `StubScenario` (`06-adapters.md` §9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StubQuotaEntry {
    pub window: String,
    #[serde(default)]
    pub used_fraction: Option<f64>,
    /// RFC 3339 timestamp, relative duration like `"+96h"`, or `null`.
    #[serde(default)]
    pub resets_at: Option<Value>,
    #[serde(default)]
    pub window_duration_secs: Option<i64>,
    #[serde(default)]
    pub source: Option<String>,
}

/// File write step in a scenario (`06-adapters.md` §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StubWriteFile {
    /// Path relative to the leg's clone root.
    pub path: String,
    /// Inline file contents (alternative to `from`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Optional source file path to copy from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<PathBuf>,
}

/// Simple text patch step in a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StubPatch {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<String>,
}

/// `./ask` invocation step in a scenario (`06-adapters.md` §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StubAskStep {
    pub verb: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional explicit binary path (defaults to `./ask` inside the clone cwd).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<PathBuf>,
}

/// One timed step replayed by `hx-stub` (`06-adapters.md` §9).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StubStep {
    #[serde(default)]
    pub after_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<StubWriteFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<StubPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<StubAskStep>,
    /// Extra wall sleep in milliseconds (scaled by `HX_STUB_TIME_SCALE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_ms: Option<u64>,
}

/// Expected outcome recorded inside a scenario for self-checking tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StubExpect {
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Complete scenario file played by `hx-stub` (`06-adapters.md` §9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StubScenario {
    pub v: u32,
    pub imitates: String,
    pub tool_version: String,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_note: Option<String>,
    #[serde(default)]
    pub quota: Vec<StubQuotaEntry>,
    #[serde(default)]
    pub steps: Vec<StubStep>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// If true, `hx-stub` installs `SIG_IGN` for `SIGTERM` (M1-T02).
    #[serde(default)]
    pub ignore_sigterm: bool,
    /// If true, `hx-stub` stays alive silently after steps until killed (M1-T01f / M1-T02).
    #[serde(default)]
    pub hang_forever: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<StubExpect>,
}

impl StubScenario {
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        let scenario: Self = serde_json::from_str(&raw)?;
        if scenario.v != 1 {
            return Err(AdapterError::InvalidScenario(format!(
                "unsupported scenario version {} in {}",
                scenario.v,
                path.display()
            )));
        }
        Ok(scenario)
    }

    pub fn write_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    /// Resolves scenario quota entries against `now` (expanding relative strings like `"+96h"`).
    pub fn resolve_quota(&self, now: DateTime<Utc>) -> Vec<QuotaProbeRow> {
        self.quota
            .iter()
            .map(|entry| {
                let resets_at = entry
                    .resets_at
                    .as_ref()
                    .and_then(|v| parse_timestamp_or_relative(v, now));
                QuotaProbeRow {
                    provider: self.imitates.clone(),
                    window: entry.window.clone(),
                    used_fraction: entry.used_fraction,
                    resets_at,
                    window_duration_secs: entry.window_duration_secs,
                    source: entry
                        .source
                        .clone()
                        .unwrap_or_else(|| "stub_scenario".to_string()),
                    observed_at: now,
                }
            })
            .collect()
    }
}

/// Builds a `ClaudeAdapter` configured to run the real `hx-stub` binary with `scenario_path`.
///
/// The real `ClaudeAdapter` argument builder, env allow-list, process-group spawning,
/// raw stdout/stderr audit capture, stream parser, and `classify` logic all run unmodified!
pub fn build_claude_stub_adapter(
    hx_stub_bin: PathBuf,
    scenario_path: &Path,
    resume_scenario_path: Option<&Path>,
    pinned_version: &str,
    clock: Arc<dyn Clock>,
) -> ClaudeAdapter {
    let mut extra_args = vec![
        "--scenario".to_string(),
        scenario_path.to_string_lossy().to_string(),
    ];
    if let Some(resume_path) = resume_scenario_path {
        extra_args.push("--resume-scenario".to_string());
        extra_args.push(resume_path.to_string_lossy().to_string());
    }

    let mut extra_env = BTreeMap::new();
    extra_env.insert("HX_STUB_TIME_SCALE".to_string(), "0".to_string());

    let cfg = ClaudeAdapterConfig {
        binary_path: hx_stub_bin,
        pinned_version: pinned_version.to_string(),
        pinned_sha256: None,
        doctor_passed_version: Some(pinned_version.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        quarantined: false,
        disabled: false,
        clearance: Clearance::Private,
        env_config: EnvConfig::default(),
        parent_env_override: Some(BTreeMap::new()),
        extra_args,
        extra_env,
        stop_grace_ms: 200,
        context_limit_tokens: Some(150_000),
        quota_probe_mode: QuotaProbeMode::SubprocessArgs(vec!["--quota-probe".to_string()]),
        clock,
        ..ClaudeAdapterConfig::default()
    };
    ClaudeAdapter::new(cfg)
}

// ---------------------------------------------------------------------------
// Documented & invented scenario builders covering M1-T01a..l, M1-T02, and normal legs
// ---------------------------------------------------------------------------

/// M1-T01a: Plan limit with reset time (`system/api_retry` + D31 `subtype: "success", is_error: true`).
pub fn scenario_m1_t01a_quota_with_reset(resets_at_unix: i64) -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some(
            "system/api_retry and D31 is_error+success trap from docs/EVIDENCE.md §4.1".to_string(),
        ),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(1.0),
            resets_at: Some(json!(resets_at_unix)),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "system", "subtype": "init", "session_id": "stub-sess-a"})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "system",
                        "subtype": "api_retry",
                        "error": "rate_limit",
                        "usage_limit": {
                            "resets_at": resets_at_unix,
                            "rate_limit_type": "seven_day"
                        }
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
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
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "QUOTA".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01b: Limit with no reset time (bare rate limit, probe returns 100% used with null resets_at).
pub fn scenario_m1_t01b_quota_without_reset() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some("limit without resets_at per M1-T01b & 07-quota.md §11".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(1.0),
            resets_at: None,
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "system", "subtype": "api_retry", "error": "rate_limit"})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "result",
                        "subtype": "error_during_execution",
                        "is_error": true,
                        "result": "HTTP 429 Too Many Requests"
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "QUOTA".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01c: Throttle text with quota left (`06-adapters.md` §3.1).
pub fn scenario_m1_t01c_throttle_with_quota_left() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Claude throttle text from docs/EVIDENCE.md §4.1".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.35),
            resets_at: Some(json!("+96h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "Server is temporarily limiting requests (not your usage limit)"
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "THROTTLE".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01d: Bare 429 on a large context (195k input tokens) with quota left -> `CONTEXT`.
pub fn scenario_m1_t01d_bare_429_large_context() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "reported".to_string(),
        origin_note: Some(
            "Large context bare 429 (195k input tokens, quota left) per M1-T01d & 06-adapters.md §3.2"
                .to_string(),
        ),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.25),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({
                        "type": "assistant",
                        "message": {
                            "content": [{"type": "text", "text": "Inspecting full context..."}],
                            "usage": {"input_tokens": 45000, "cache_read_input_tokens": 150000, "output_tokens": 500}
                        }
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "result",
                        "subtype": "error_during_execution",
                        "is_error": true,
                        "result": "RESOURCE_EXHAUSTED (code 429)"
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "CONTEXT".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01e: Clean exit 0 with `subtype: "success", is_error: false`, but no `result.json`.
pub fn scenario_m1_t01e_clean_exit_no_artifact() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Clean exit without result.json per M1-T01e & D31".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.20),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "system", "subtype": "init", "session_id": "stub-sess-e"})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "assistant",
                        "message": {
                            "content": [{"type": "text", "text": "Finished exploring without writing result.json."}],
                            "usage": {"input_tokens": 1200, "output_tokens": 140}
                        }
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "result": "Done"
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "NO_ARTIFACT".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01f: Silent hanging session (stays alive quietly until harness stops its process group).
pub fn scenario_m1_t01f_silent_hang() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Silent session that never finishes, per M1-T01f".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.20),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({"type": "system", "subtype": "init", "session_id": "stub-sess-hang"})
                    .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: None,
        ignore_sigterm: false,
        hang_forever: true,
        expect: Some(StubExpect {
            class: "HUNG".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01g: Always fails with an unrecognised error.
pub fn scenario_m1_t01g_always_fail() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Always-failing tool session per M1-T01g".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.20),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": "internal tool crash: unexpected EOF"
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "ERROR".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01h: Model safeguard refusal (`origin: "invented"` per `fixtures/README.md` §3.3 OPEN note).
pub fn scenario_m1_t01h_safeguard_refusal() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "invented".to_string(),
        origin_note: Some(
            "Placeholder safeguard refusal per fixtures/README.md §3.3 OPEN note".to_string(),
        ),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.20),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": "Request blocked by usage policy safeguard refusal."
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "REFUSED".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01i: Sign-in lost / expired (`origin: "invented"` per `fixtures/README.md` §3.3 OPEN note).
pub fn scenario_m1_t01i_auth_lost() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Placeholder auth loss per fixtures/README.md §3.3".to_string()),
        quota: Vec::new(),
        steps: vec![StubStep {
            stderr: Some("Error: Not logged in · Please run /login".to_string()),
            stdout: Some(
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": "authentication_error: OAuth token expired"
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "AUTH".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01j: Denied tool call with exit code 0 (`permission_denials` non-empty).
pub fn scenario_m1_t01j_denied_tool_exit_0() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some(
            "Claude permission_denials with exit 0 per 06-adapters.md §3.1 & M1-T01j".to_string(),
        ),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.20),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": "Attempted to run command.",
                    "permission_denials": [
                        {"tool_name": "Bash", "tool_input": {"command": "cargo test"}}
                    ]
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "DENIED".to_string(),
            resets_at: None,
        }),
    }
}

/// M1-T01l: Version mismatch (`2.1.999` vs pinned `2.1.358`).
pub fn scenario_m1_t01l_version_mismatch() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.999".to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Version drift triggers quarantine per M1-T01l & D34".to_string()),
        quota: Vec::new(),
        steps: Vec::new(),
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: None,
    }
}

/// M1-T02: Process that ignores SIGTERM and must be terminated via SIGKILL to its process group.
pub fn scenario_m1_t02_ignore_sigterm() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Stub ignoring polite SIGTERM per M1-T02".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.15),
            resets_at: Some(json!("+120h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({"type": "system", "subtype": "init", "session_id": "stub-sess-sigterm"})
                    .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: None,
        ignore_sigterm: true,
        hang_forever: true,
        expect: Some(StubExpect {
            class: "OK".to_string(),
            resets_at: None,
        }),
    }
}

/// Normal leg scenario: writes a clone file, writes `result.json`, optionally invokes `./ask`.
pub fn scenario_normal_leg_with_write_and_ask(ask_step: Option<StubAskStep>) -> StubScenario {
    let mut steps = vec![
        StubStep {
            stdout: Some(
                json!({"type": "system", "subtype": "init", "session_id": "stub-sess-ok"})
                    .to_string(),
            ),
            ..Default::default()
        },
        StubStep {
            write: Some(StubWriteFile {
                path: "src/candidate.txt".to_string(),
                content: Some("optimized=true\n".to_string()),
                from: None,
            }),
            stdout: Some(
                json!({
                    "type": "assistant",
                    "message": {
                        "content": [
                            {"type": "text", "text": "Applied optimization to src/candidate.txt."},
                            {"type": "tool_use", "name": "Edit", "input": {"file_path": "src/candidate.txt"}}
                        ],
                        "usage": {"input_tokens": 2400, "output_tokens": 350}
                    }
                })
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
                        "question": "q1",
                        "answer": "decisive",
                        "summary": "Candidate change applied.",
                        "commit": "last",
                        "evidence": ["v1"],
                        "cards": [],
                        "surprises": [],
                        "unfinished": ""
                    })
                    .to_string(),
                ),
                from: None,
            }),
            ..Default::default()
        },
    ];

    if let Some(ask) = ask_step {
        steps.push(StubStep {
            ask: Some(ask),
            ..Default::default()
        });
    }

    steps.push(StubStep {
        stdout: Some(
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": "Finished cleanly.",
                "usage": {"input_tokens": 2400, "output_tokens": 350}
            })
            .to_string(),
        ),
        ..Default::default()
    });

    StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Normal toy leg editing clone and handing in result.json".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.18),
            resets_at: Some(json!("+140h")),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps,
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "OK".to_string(),
            resets_at: None,
        }),
    }
}

/// Builds a `CodexAdapter` configured to drive the real `hx-stub` binary with `scenario_path`.
///
/// The real `CodexAdapter` argument builder, serial sign-in guard, env allow-list, process-group
/// spawning, `codex app-server` JSON-RPC quota probe, stream parser, and `classify` all run unmodified.
pub fn build_codex_stub_adapter(
    hx_stub_bin: PathBuf,
    scenario_path: &Path,
    resume_scenario_path: Option<&Path>,
    pinned_version: &str,
    clock: Arc<dyn Clock>,
) -> CodexAdapter {
    let mut extra_args = vec![
        "--scenario".to_string(),
        scenario_path.to_string_lossy().to_string(),
    ];
    if let Some(resume_path) = resume_scenario_path {
        extra_args.push("--resume-scenario".to_string());
        extra_args.push(resume_path.to_string_lossy().to_string());
    }

    let mut extra_env = BTreeMap::new();
    extra_env.insert("HX_STUB_TIME_SCALE".to_string(), "0".to_string());

    let cfg = CodexAdapterConfig {
        binary_path: hx_stub_bin,
        pinned_version: pinned_version.to_string(),
        pinned_sha256: None,
        doctor_passed_version: Some(pinned_version.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        quarantined: false,
        disabled: false,
        clearance: Clearance::Private,
        env_config: EnvConfig::default(),
        parent_env_override: Some(BTreeMap::new()),
        extra_args,
        extra_env,
        stop_grace_ms: 200,
        quota_probe_mode: CodexQuotaProbeMode::AppServer,
        clock,
        ..CodexAdapterConfig::default()
    };
    CodexAdapter::new(cfg)
}

/// Builds an `AgyAdapter` configured to drive the real `hx-stub` binary with `scenario_path`.
///
/// The real `AgyAdapter` argument builder, Gemini-pool checks, session ceiling enforcement,
/// `agy usage --json` quota probe, stderr soft-denial scanner, stream parser, and `classify` run unmodified.
pub fn build_agy_stub_adapter(
    hx_stub_bin: PathBuf,
    scenario_path: &Path,
    resume_scenario_path: Option<&Path>,
    pinned_version: &str,
    clock: Arc<dyn Clock>,
) -> AgyAdapter {
    let mut extra_args = vec![
        "--scenario".to_string(),
        scenario_path.to_string_lossy().to_string(),
    ];
    if let Some(resume_path) = resume_scenario_path {
        extra_args.push("--resume-scenario".to_string());
        extra_args.push(resume_path.to_string_lossy().to_string());
    }

    let mut extra_env = BTreeMap::new();
    extra_env.insert("HX_STUB_TIME_SCALE".to_string(), "0".to_string());

    let cfg = AgyAdapterConfig {
        binary_path: hx_stub_bin,
        pinned_version: pinned_version.to_string(),
        pinned_sha256: None,
        doctor_passed_version: Some(pinned_version.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        quarantined: false,
        disabled: false,
        clearance: Clearance::Open,
        env_config: EnvConfig::default(),
        parent_env_override: Some(BTreeMap::new()),
        extra_args,
        extra_env,
        stop_grace_ms: 200,
        context_limit_tokens: DEFAULT_AGY_CONTEXT_LIMIT_TOKENS,
        quota_probe_mode: AgyQuotaProbeMode::AgyUsageJson,
        clock,
        ..AgyAdapterConfig::default()
    };
    AgyAdapter::new(cfg)
}

// ---------------------------------------------------------------------------
// M2 Codex & Antigravity scenario builders
// ---------------------------------------------------------------------------

/// Normal Codex leg: edits clone, writes `result.json`, emits `thread.started` and `turn.completed`.
pub fn scenario_codex_normal_leg() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "codex".to_string(),
        tool_version: DEFAULT_CODEX_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Normal Codex leg editing clone and handing in result.json".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.37),
            resets_at: Some(json!("+120h")),
            window_duration_secs: Some(7 * 86_400),
            source: Some("account/rateLimits/read".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "thread.started", "thread_id": "codex-thread-ok-1"}).to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(json!({"type": "turn.started"}).to_string()),
                ..Default::default()
            },
            StubStep {
                write: Some(StubWriteFile {
                    path: "src/codex_candidate.txt".to_string(),
                    content: Some("codex_opt=true\n".to_string()),
                    from: None,
                }),
                stdout: Some(
                    json!({
                        "type": "item.completed",
                        "item": {"type": "agent_message", "text": "Implemented Codex optimization."}
                    })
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
                            "question": "q1",
                            "answer": "decisive",
                            "summary": "Codex candidate change applied.",
                            "commit": "last",
                            "evidence": ["v1"],
                            "cards": [],
                            "surprises": [],
                            "unfinished": ""
                        })
                        .to_string(),
                    ),
                    from: None,
                }),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "turn.completed",
                        "usage": {"input_tokens": 3100, "cached_input_tokens": 500, "output_tokens": 420}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "OK".to_string(),
            resets_at: None,
        }),
    }
}

/// Codex clean exit without `result.json` (used to test `codex exec resume <SESSION_ID>`).
pub fn scenario_codex_clean_no_artifact() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "codex".to_string(),
        tool_version: DEFAULT_CODEX_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Codex clean exit without result.json for resume test".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.25),
            resets_at: Some(json!("+120h")),
            window_duration_secs: Some(7 * 86_400),
            source: Some("account/rateLimits/read".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "thread.started", "thread_id": "codex-thread-resume-42"})
                        .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({"type": "turn.completed", "usage": {"input_tokens": 1100, "output_tokens": 90}})
                        .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "NO_ARTIFACT".to_string(),
            resets_at: None,
        }),
    }
}

/// Codex plan limit: `"You've hit your usage limit ... try again at ..."` -> `QUOTA`.
pub fn scenario_codex_usage_limit() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "codex".to_string(),
        tool_version: DEFAULT_CODEX_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some("EVIDENCE.md §4.2: You've hit your usage limit".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(1.0),
            resets_at: Some(json!("+48h")),
            window_duration_secs: Some(7 * 86_400),
            source: Some("account/rateLimits/read".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "thread.started", "thread_id": "codex-thread-q"}).to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "turn.failed",
                        "error": {"message": "You've hit your usage limit. Upgrade to Pro or try again at 3:45 PM."}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "QUOTA".to_string(),
            resets_at: None,
        }),
    }
}

/// Codex throttle: `"exceeded retry limit, last status: 429 Too Many Requests"` -> `THROTTLE` (NEVER `QUOTA`).
pub fn scenario_codex_throttle_429() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "codex".to_string(),
        tool_version: DEFAULT_CODEX_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some(
            "EVIDENCE.md §4.2: exceeded retry limit, last status: 429 Too Many Requests -> THROTTLE"
                .to_string(),
        ),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.41),
            resets_at: Some(json!("+110h")),
            window_duration_secs: Some(7 * 86_400),
            source: Some("account/rateLimits/read".to_string()),
        }],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "thread.started", "thread_id": "codex-thread-th"}).to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "turn.failed",
                        "error": {"message": "exceeded retry limit, last status: 429 Too Many Requests"}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "THROTTLE".to_string(),
            resets_at: None,
        }),
    }
}

/// Codex hanging leg (for testing serial sign-in lock and process-group stop).
pub fn scenario_codex_hang() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "codex".to_string(),
        tool_version: DEFAULT_CODEX_VERSION.to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Hanging Codex leg for serial sign-in and stop tests".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(0.30),
            resets_at: Some(json!("+120h")),
            window_duration_secs: Some(7 * 86_400),
            source: Some("account/rateLimits/read".to_string()),
        }],
        steps: vec![StubStep {
            stdout: Some(
                json!({"type": "thread.started", "thread_id": "codex-thread-hang"}).to_string(),
            ),
            ..Default::default()
        }],
        exit_code: None,
        ignore_sigterm: false,
        hang_forever: true,
        expect: Some(StubExpect {
            class: "HUNG".to_string(),
            resets_at: None,
        }),
    }
}

/// Normal Antigravity (`agy`) leg: edits clone, writes `result.json`, emits `status: "SUCCESS"`.
pub fn scenario_agy_normal_leg() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some("Normal open agy leg editing clone and writing result.json".to_string()),
        quota: vec![
            StubQuotaEntry {
                window: "five_hour".to_string(),
                used_fraction: Some(0.15),
                resets_at: Some(json!("+4h")),
                window_duration_secs: Some(5 * 3600),
                source: Some("agy usage --json".to_string()),
            },
            StubQuotaEntry {
                window: "week".to_string(),
                used_fraction: Some(0.22),
                resets_at: Some(json!("+130h")),
                window_duration_secs: Some(7 * 86_400),
                source: Some("agy usage --json".to_string()),
            },
        ],
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({"type": "init", "conversation_id": "agy-conv-ok-1"}).to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                write: Some(StubWriteFile {
                    path: "src/agy_patch.txt".to_string(),
                    content: Some("agy_lift=true\n".to_string()),
                    from: None,
                }),
                stdout: Some(
                    json!({
                        "type": "assistant",
                        "conversation_id": "agy-conv-ok-1",
                        "text": "Lifted public piece cleanly."
                    })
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
                            "question": "q-open-1",
                            "answer": "decisive",
                            "summary": "Public piece lifted onto public tree.",
                            "commit": "last",
                            "evidence": ["v1"],
                            "cards": [],
                            "surprises": [],
                            "unfinished": ""
                        })
                        .to_string(),
                    ),
                    from: None,
                }),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "result",
                        "conversation_id": "agy-conv-ok-1",
                        "status": "SUCCESS",
                        "num_turns": 2,
                        "usage": {"input_tokens": 9500, "output_tokens": 600}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "OK".to_string(),
            resets_at: None,
        }),
    }
}

/// Antigravity soft-denied tool call: notice ONLY on stderr, `status: "SUCCESS"`, exit code 0 -> `DENIED` (NEVER `OK`).
pub fn scenario_agy_soft_denied_exit_0() -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        origin: "documented".to_string(),
        origin_note: Some(
            "EVIDENCE.md §4.3 & D31: soft-denied tool call exits 0 -> DENIED".to_string(),
        ),
        quota: vec![
            StubQuotaEntry {
                window: "five_hour".to_string(),
                used_fraction: Some(0.10),
                resets_at: Some(json!("+4h")),
                window_duration_secs: Some(5 * 3600),
                source: Some("agy usage --json".to_string()),
            },
            StubQuotaEntry {
                window: "week".to_string(),
                used_fraction: Some(0.12),
                resets_at: Some(json!("+140h")),
                window_duration_secs: Some(7 * 86_400),
                source: Some("agy usage --json".to_string()),
            },
        ],
        steps: vec![StubStep {
            stderr: Some(
                "Warning: tool call soft-denied (run_shell_command requires user approval)"
                    .to_string(),
            ),
            stdout: Some(
                json!({
                    "type": "result",
                    "conversation_id": "agy-conv-denied-1",
                    "status": "SUCCESS",
                    "num_turns": 1,
                    "usage": {"input_tokens": 3000, "output_tokens": 110}
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "DENIED".to_string(),
            resets_at: None,
        }),
    }
}

/// Antigravity bare 429 with quota left (`small_context = true` -> `THROTTLE`, `false` -> `CONTEXT`).
pub fn scenario_agy_bare_429_with_quota_left(input_tokens: u64) -> StubScenario {
    let expected_class = if input_tokens > DEFAULT_AGY_CONTEXT_LIMIT_TOKENS {
        "CONTEXT"
    } else {
        "THROTTLE"
    };
    StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        origin: "reported".to_string(),
        origin_note: Some(
            "EVIDENCE.md §4.3: bare RESOURCE_EXHAUSTED (code 429) with quota left".to_string(),
        ),
        quota: vec![
            StubQuotaEntry {
                window: "five_hour".to_string(),
                used_fraction: Some(0.15),
                resets_at: Some(json!("+4h")),
                window_duration_secs: Some(5 * 3600),
                source: Some("agy usage --json".to_string()),
            },
            StubQuotaEntry {
                window: "week".to_string(),
                used_fraction: Some(0.20),
                resets_at: Some(json!("+130h")),
                window_duration_secs: Some(7 * 86_400),
                source: Some("agy usage --json".to_string()),
            },
        ],
        steps: vec![StubStep {
            stdout: Some(
                json!({
                    "type": "result",
                    "conversation_id": "agy-conv-429",
                    "status": "ERROR",
                    "error": "RESOURCE_EXHAUSTED (code 429)",
                    "usage": {"input_tokens": input_tokens, "output_tokens": 120}
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(1),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: expected_class.to_string(),
            resets_at: None,
        }),
    }
}

/// Antigravity hanging leg (used to verify session ceiling=1 refusal vs ceiling=2 acceptance).
pub fn scenario_agy_hang(version: &str) -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: version.to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Hanging agy leg for M2-T04 concurrency ceiling tests".to_string()),
        quota: vec![
            StubQuotaEntry {
                window: "five_hour".to_string(),
                used_fraction: Some(0.10),
                resets_at: Some(json!("+4h")),
                window_duration_secs: Some(5 * 3600),
                source: Some("agy usage --json".to_string()),
            },
            StubQuotaEntry {
                window: "week".to_string(),
                used_fraction: Some(0.10),
                resets_at: Some(json!("+140h")),
                window_duration_secs: Some(7 * 86_400),
                source: Some("agy usage --json".to_string()),
            },
        ],
        steps: vec![StubStep {
            stdout: Some(
                json!({"type": "init", "conversation_id": "{{UNIQUE_CONV_ID}}"}).to_string(),
            ),
            ..Default::default()
        }],
        exit_code: None,
        ignore_sigterm: false,
        hang_forever: true,
        expect: Some(StubExpect {
            class: "HUNG".to_string(),
            resets_at: None,
        }),
    }
}

/// Antigravity M2-T04 isolated marker echo scenario: each process returns its own prompt marker
/// and a unique per-process `conversation_id`.
pub fn scenario_agy_isolation_clean(version: &str) -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: version.to_string(),
        origin: "invented".to_string(),
        origin_note: Some("M2-T04 passing two-process isolation marker scenario".to_string()),
        quota: Vec::new(),
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({
                        "type": "assistant",
                        "conversation_id": "{{UNIQUE_CONV_ID}}",
                        "text": "{{PROMPT}}"
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "result",
                        "conversation_id": "{{UNIQUE_CONV_ID}}",
                        "status": "SUCCESS",
                        "num_turns": 1,
                        "usage": {"input_tokens": 120, "output_tokens": 20}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "OK".to_string(),
            resets_at: None,
        }),
    }
}

/// Antigravity M2-T04 failing isolation scenario: simulates shared conversation ID / cross-talk
/// (the 1.5.17 hazard documented in `EVIDENCE.md` §4.3).
pub fn scenario_agy_isolation_shared_conv_failure(version: &str) -> StubScenario {
    StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: version.to_string(),
        origin: "reported".to_string(),
        origin_note: Some(
            "M2-T04 failing two-process isolation scenario simulating shared conversation takeover"
                .to_string(),
        ),
        quota: Vec::new(),
        steps: vec![
            StubStep {
                stdout: Some(
                    json!({
                        "type": "assistant",
                        "conversation_id": "agy-shared-conv-hijacked",
                        "text": "{{PROMPT}} {{CROSS_TALK_TEXT}}"
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
            StubStep {
                stdout: Some(
                    json!({
                        "type": "result",
                        "conversation_id": "agy-shared-conv-hijacked",
                        "status": "SUCCESS",
                        "num_turns": 1,
                        "usage": {"input_tokens": 120, "output_tokens": 20}
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        ],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: Some(StubExpect {
            class: "OK".to_string(),
            resets_at: None,
        }),
    }
}
