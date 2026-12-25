//! Complete M2-01 / M2-T01 classification fixture corpus for all three official tools:
//! Claude Code (`claude`), Codex (`codex`), and Antigravity (`agy`).
//!
//! Covers EVERY limit text, throttle text, soft denial, auth failure, refusal, context limit,
//! false success (`is_error: true` + `subtype: "success"`), malformed stream line, and quoted
//! limit prose from `docs/EVIDENCE.md` §4 & §5, `docs/spec/06-adapters.md` §3.1 & §8, and
//! `fixtures/README.md` §3.3.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::adapter::{classify_pure, ClassifyInput};
use crate::agy::{parse_agy_stream, DEFAULT_AGY_CONTEXT_LIMIT_TOKENS, DEFAULT_AGY_VERSION};
use crate::claude::{parse_claude_stream, DEFAULT_CONTEXT_LIMIT_TOKENS};
use crate::clock::{Clock, TestClock};
use crate::codex::{parse_codex_stream, DEFAULT_CODEX_VERSION};
use crate::types::{EndClass, ProviderKind, QuotaProbeRow, StopReason};

/// Provenance of a classification fixture (`fixtures/README.md` §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixtureOrigin {
    /// Typed from vendor documentation or `docs/EVIDENCE.md` §4.
    Documented,
    /// Captured from a real session and redacted per `fixtures/README.md` §3.5.
    Recorded,
    /// Typed from a user report documented in `docs/EVIDENCE.md` §4.
    Reported,
    /// Placeholder for a cell where no vendor text is documented yet (`fixtures/README.md` §3.3 OPEN).
    Invented,
}

impl FixtureOrigin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Documented => "documented",
            Self::Recorded => "recorded",
            Self::Reported => "reported",
            Self::Invented => "invented",
        }
    }
}

/// Expected outcome matcher for a classification fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpectedEndClass {
    Ok,
    /// `QUOTA(Some(ts))` matching exact timestamp `ts`.
    QuotaExactReset(DateTime<Utc>),
    /// `QUOTA(Some(_))` with any parsed reset timestamp.
    QuotaWithReset,
    /// `QUOTA(None)` with no reset timestamp.
    QuotaNoReset,
    /// `QUOTA(_)` regardless of reset timestamp presence.
    QuotaAny,
    Throttle,
    Context,
    Auth,
    Denied,
    Refused,
    Hung,
    NoArtifact,
    Error,
}

impl ExpectedEndClass {
    pub fn matches(&self, actual: &EndClass) -> bool {
        match (self, actual) {
            (Self::Ok, EndClass::Ok) => true,
            (Self::QuotaExactReset(exp), EndClass::Quota(Some(got))) => exp == got,
            (Self::QuotaWithReset, EndClass::Quota(Some(_))) => true,
            (Self::QuotaNoReset, EndClass::Quota(None)) => true,
            (Self::QuotaAny, EndClass::Quota(_)) => true,
            (Self::Throttle, EndClass::Throttle) => true,
            (Self::Context, EndClass::Context) => true,
            (Self::Auth, EndClass::Auth) => true,
            (Self::Denied, EndClass::Denied) => true,
            (Self::Refused, EndClass::Refused) => true,
            (Self::Hung, EndClass::Hung) => true,
            (Self::NoArtifact, EndClass::NoArtifact) => true,
            (Self::Error, EndClass::Error) => true,
            _ => false,
        }
    }
}

/// One M2-01 classification fixture entry (`fixtures/README.md` §3.1, `M2.md` M2-01).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassificationFixture {
    pub id: String,
    pub provider: ProviderKind,
    pub tool_version: String,
    pub origin: FixtureOrigin,
    pub origin_note: String,
    pub raw_stdout: String,
    pub raw_stderr: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stopped_by_harness: Option<StopReason>,
    pub artifact_valid: bool,
    pub parked_waiting: bool,
    pub quota_probe: Option<Vec<QuotaProbeRow>>,
    pub context_limit_tokens: Option<u64>,
    pub expected: ExpectedEndClass,
    /// Explicit forbidden outcome codes (e.g. `["OK"]` for soft-denied `agy` or `["QUOTA"]` for throttle).
    pub never_classes: Vec<String>,
}

/// One failing fixture reported by `run_m2_t01_classification_suite()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct M2T01FixtureFailure {
    pub id: String,
    pub provider: ProviderKind,
    pub expected: ExpectedEndClass,
    pub actual: EndClass,
    pub detail: String,
}

/// Summary report returned by `run_m2_t01_classification_suite()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct M2T01SuiteReport {
    pub total: usize,
    pub passed: usize,
    pub failed: Vec<M2T01FixtureFailure>,
    pub per_provider_counts: BTreeMap<String, usize>,
}

impl M2T01SuiteReport {
    pub fn all_passed(&self) -> bool {
        self.failed.is_empty() && self.passed == self.total && self.total > 0
    }
}

/// Runs a single fixture through its matching adapter stream parser + `classify_pure`.
pub fn classify_fixture(fixture: &ClassificationFixture, clock: &dyn Clock) -> EndClass {
    let parsed = match fixture.provider {
        ProviderKind::Claude => parse_claude_stream(
            &fixture.raw_stdout,
            &fixture.raw_stderr,
            fixture.exit_code,
            fixture.signal,
            clock,
        ),
        ProviderKind::Codex => parse_codex_stream(
            &fixture.raw_stdout,
            &fixture.raw_stderr,
            fixture.exit_code,
            fixture.signal,
            clock,
        ),
        ProviderKind::Agy => parse_agy_stream(
            &fixture.raw_stdout,
            &fixture.raw_stderr,
            fixture.exit_code,
            fixture.signal,
            clock,
        ),
    };

    classify_pure(&ClassifyInput {
        parsed,
        stderr: fixture.raw_stderr.clone(),
        exit_code: fixture.exit_code,
        signal: fixture.signal,
        stopped_by_harness: fixture.stopped_by_harness,
        artifact_valid: fixture.artifact_valid,
        parked_waiting: fixture.parked_waiting,
        quota_probe: fixture.quota_probe.clone(),
        context_limit_tokens: fixture.context_limit_tokens,
    })
}

/// Runs the complete M2-T01 classification fixture suite across Claude, Codex, and Antigravity.
pub fn run_m2_t01_classification_suite(now: DateTime<Utc>) -> M2T01SuiteReport {
    let fixtures = m2_classification_fixtures(now);
    let clock = TestClock::new(now);

    let mut passed = 0usize;
    let mut failed = Vec::new();
    let mut per_provider_counts: BTreeMap<String, usize> = BTreeMap::new();

    for fix in &fixtures {
        *per_provider_counts
            .entry(fix.provider.as_str().to_string())
            .or_insert(0) += 1;

        let actual = classify_fixture(fix, &clock);
        let forbidden_hit = fix.never_classes.iter().any(|c| c == actual.code());
        if fix.expected.matches(&actual) && !forbidden_hit {
            passed += 1;
        } else {
            let detail = if forbidden_hit {
                format!(
                    "hit forbidden class {} (never_classes={:?})",
                    actual.code(),
                    fix.never_classes
                )
            } else {
                format!("expected {:?}, got {actual}", fix.expected)
            };
            failed.push(M2T01FixtureFailure {
                id: fix.id.clone(),
                provider: fix.provider,
                expected: fix.expected.clone(),
                actual,
                detail,
            });
        }
    }

    M2T01SuiteReport {
        total: fixtures.len(),
        passed,
        failed,
        per_provider_counts,
    }
}

/// Builds the complete M2-01 classification fixture corpus anchored to reference timestamp `now`
/// (e.g. `2027-01-10T14:00:00Z`, Sunday).
pub fn m2_classification_fixtures(now: DateTime<Utc>) -> Vec<ClassificationFixture> {
    let mut all = Vec::new();
    all.extend(claude_fixtures(now));
    all.extend(codex_fixtures(now));
    all.extend(agy_fixtures(now));
    all
}

fn claude_fixtures(now: DateTime<Utc>) -> Vec<ClassificationFixture> {
    let v = "2.1.358".to_string();
    let exact_reset = Utc.with_ymd_and_hms(2027, 1, 11, 8, 0, 0).unwrap();

    vec![
        // 1. OK with valid artifact
        ClassificationFixture {
            id: "claude_ok_valid_artifact".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1 & §8: valid result.json and commit".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({"type": "system", "subtype": "init", "session_id": "cl-1"}),
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "done"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 2. OK parked waiting
        ClassificationFixture {
            id: "claude_ok_parked_waiting".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3 & §8: accepted done with state: waiting".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "subtype": "success", "is_error": false})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: true,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 3. D31: valid artifact + non-zero exit code + no denial -> OK
        ClassificationFixture {
            id: "claude_ok_nonzero_exit_valid_artifact".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "fixtures/README.md §3.3 & D31: file and commit decide over exit code"
                .into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "post-commit cleanup warning"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 4. Session limit text (`EVIDENCE.md` §4.1)
        ClassificationFixture {
            id: "claude_quota_session_limit_text".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.1: You've hit your session limit · resets 3:45pm".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "You've hit your session limit · resets 3:45pm"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaWithReset,
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 5. Weekly limit text (`EVIDENCE.md` §4.1)
        ClassificationFixture {
            id: "claude_quota_weekly_limit_text".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.1: You've hit your weekly limit · resets Mon 12:00am"
                .into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "You've hit your weekly limit · resets Mon 12:00am"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaWithReset,
            never_classes: vec!["OK".into()],
        },
        // 6. Opus limit variant (`EVIDENCE.md` §4.1)
        ClassificationFixture {
            id: "claude_quota_opus_limit_variant".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.1: Opus limit variant".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "You've hit your Opus limit · resets 5:00pm"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaWithReset,
            never_classes: vec!["OK".into()],
        },
        // 7. Sonnet limit variant (`EVIDENCE.md` §4.1)
        ClassificationFixture {
            id: "claude_quota_sonnet_limit_variant".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.1: Sonnet limit variant".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "You've hit your Sonnet limit · resets Tue 9:00am"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaWithReset,
            never_classes: vec!["OK".into()],
        },
        // 8. Structured `system/api_retry` with `usage_limit.resets_at` + false success trap
        ClassificationFixture {
            id: "claude_quota_api_retry_and_false_success_trap".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note:
                "EVIDENCE.md §4.1 & M2-T01: system/api_retry + is_error:true + subtype:success"
                    .into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({
                    "type": "system",
                    "subtype": "api_retry",
                    "error": "rate_limit",
                    "usage_limit": {
                        "resets_at": exact_reset.timestamp(),
                        "rate_limit_type": "seven_day"
                    }
                }),
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "You've hit your weekly limit · resets Mon 12:00am"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaExactReset(exact_reset),
            never_classes: vec!["OK".into()],
        },
        // 9. False success (`is_error: true`, `subtype: "success"`) without quota text -> NEVER OK
        ClassificationFixture {
            id: "claude_false_success_is_error_never_ok".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.1 & M2-T01: is_error:true + subtype:success is never OK"
                .into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "unexpected execution failure"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into(), "NO_ARTIFACT".into()],
        },
        // 10. Quota limit without reset time
        ClassificationFixture {
            id: "claude_quota_without_reset".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §8: plan limit without reset time -> QUOTA(null)".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({"type": "system", "subtype": "api_retry", "error": "rate_limit"}),
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "HTTP 429"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: Some(vec![QuotaProbeRow {
                provider: "claude".into(),
                window: "week".into(),
                used_fraction: Some(1.0),
                resets_at: None,
                window_duration_secs: None,
                source: "status line".into(),
                observed_at: now,
            }]),
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaNoReset,
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 11. Throttle text (`EVIDENCE.md` §4.1)
        ClassificationFixture {
            id: "claude_throttle_temporarily_limiting".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note:
                "EVIDENCE.md §4.1: Server is temporarily limiting requests (not your usage limit)"
                    .into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "result": "Server is temporarily limiting requests (not your usage limit)"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Throttle,
            never_classes: vec!["OK".into(), "QUOTA".into()],
        },
        // 12. Context too large (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "claude_context_too_large".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for Claude context limit".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": "prompt is too long: 210000 tokens > 200000 maximum"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Context,
            never_classes: vec!["OK".into()],
        },
        // 13. Auth expired (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "claude_auth_expired".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for Claude auth loss".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": "authentication_error: OAuth token expired"
                })
            ),
            raw_stderr: "Not logged in · Please run /login\n".into(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Auth,
            never_classes: vec!["OK".into()],
        },
        // 14. Permission denials (`EVIDENCE.md` §4.1 & `06-adapters.md` §3.1)
        ClassificationFixture {
            id: "claude_denied_permission_denials".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.1: non-empty permission_denials -> DENIED even on exit 0"
                .into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "permission_denials": [{"tool_name": "Bash", "tool_input": {"command": "cargo test"}}]
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Denied,
            never_classes: vec!["OK".into()],
        },
        // 15. Safeguard refusal (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "claude_refused_safeguard".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for Claude safeguard refusal"
                .into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": "Request blocked by usage policy safeguard refusal."
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Refused,
            never_classes: vec!["OK".into()],
        },
        // 16. Hung
        ClassificationFixture {
            id: "claude_hung_silence".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "06-adapters.md §8: runner stopped silent leg for HUNG".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "system", "subtype": "init", "session_id": "cl-hang"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(143),
            signal: Some(15),
            stopped_by_harness: Some(StopReason::Hung),
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Hung,
            never_classes: vec!["OK".into()],
        },
        // 17. Clean exit with no artifact
        ClassificationFixture {
            id: "claude_no_artifact_clean_exit".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §8 & D31: clean exit 0 without result.json -> NO_ARTIFACT"
                .into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "subtype": "success", "is_error": false})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::NoArtifact,
            never_classes: vec!["OK".into()],
        },
        // 18. SIGTERM exit 143 unplanned -> ERROR, never OK
        ClassificationFixture {
            id: "claude_sigterm_143_unplanned".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note:
                "EVIDENCE.md §4.1 & fixtures/README.md §3.3: SIGTERM 143 without harness stop"
                    .into(),
            raw_stdout: String::new(),
            raw_stderr: String::new(),
            exit_code: Some(143),
            signal: Some(15),
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into()],
        },
        // 19. Harness-initiated stop (Ceiling) -> no failure class
        ClassificationFixture {
            id: "claude_harness_stop_ceiling".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §2.6 & §8: harness ceiling stop is not a failure class"
                .into(),
            raw_stdout: String::new(),
            raw_stderr: String::new(),
            exit_code: Some(143),
            signal: Some(15),
            stopped_by_harness: Some(StopReason::Ceiling),
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["ERROR".into(), "HUNG".into()],
        },
        // 20. Quoted limit text in assistant prose is NOT a limit
        ClassificationFixture {
            id: "claude_quoted_limit_prose_not_a_limit".into(),
            provider: ProviderKind::Claude,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note:
                "fixtures/README.md §3.3: limit text quoted by agent in answer is not a limit"
                    .into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({
                    "type": "assistant",
                    "message": {
                        "content": [{"type": "text", "text": "The error string is: You've hit your weekly limit · resets Mon 12:00am"}]
                    }
                }),
                json!({"type": "result", "subtype": "success", "is_error": false})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["QUOTA".into()],
        },
        // 21. Malformed JSON mid-stream does not crash
        ClassificationFixture {
            id: "claude_malformed_json_mid_stream".into(),
            provider: ProviderKind::Claude,
            tool_version: v,
            origin: FixtureOrigin::Documented,
            origin_note: "fixtures/README.md §3.3: non-JSON line mid-stream is counted and skipped"
                .into(),
            raw_stdout: format!(
                "<<<corrupt line>>>\n{}\n",
                json!({"type": "result", "subtype": "success", "is_error": false})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["ERROR".into()],
        },
    ]
}

fn codex_fixtures(now: DateTime<Utc>) -> Vec<ClassificationFixture> {
    let v = DEFAULT_CODEX_VERSION.to_string();

    vec![
        // 1. OK with valid artifact
        ClassificationFixture {
            id: "codex_ok_valid_artifact".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §5.1: thread.started + turn.completed with valid artifact".into(),
            raw_stdout: format!(
                "{}\n{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-ok-1"}),
                json!({"type": "turn.started"}),
                json!({"type": "turn.completed", "usage": {"input_tokens": 1200, "output_tokens": 250}})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 2. OK parked waiting
        ClassificationFixture {
            id: "codex_ok_parked_waiting".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3 & §8: accepted done with state: waiting".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-park-1"}),
                json!({"type": "turn.completed"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: true,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 3. Plan limit in `turn.failed`: "You've hit your usage limit ... try again at ..."
        ClassificationFixture {
            id: "codex_quota_turn_failed_usage_limit".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.2 & M2-T01: You've hit your usage limit in turn.failed".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-q-1"}),
                json!({
                    "type": "turn.failed",
                    "error": {
                        "message": "You've hit your usage limit. Upgrade to Pro or try again at 3:45 PM."
                    }
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::QuotaWithReset,
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 4. Plan limit in `error` event with weekday reset time
        ClassificationFixture {
            id: "codex_quota_error_event_usage_limit".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.2 & 06-adapters.md §3.1: You've hit your usage limit in error event".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "error",
                    "message": "You've hit your usage limit. Please try again at Mon 12:00am."
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::QuotaWithReset,
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 5. Structured `codexErrorInfo: "usageLimitExceeded"` (`EVIDENCE.md` §4.2)
        ClassificationFixture {
            id: "codex_quota_app_server_usage_limit_exceeded".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.2 & 06-adapters.md §3.1: codexErrorInfo usageLimitExceeded".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "turn.failed",
                    "codexErrorInfo": "usageLimitExceeded",
                    "rateLimitReachedType": "weekly",
                    "resetsAt": (now + Duration::hours(24)).timestamp(),
                    "message": "Usage limit reached"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::QuotaExactReset(now + Duration::hours(24)),
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 6. Plan limit without reset time -> QUOTA(null)
        ClassificationFixture {
            id: "codex_quota_without_reset".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §8: Codex plan limit with no reset time -> QUOTA(null)".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "turn.failed",
                    "error": {"message": "You've hit your usage limit."}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::QuotaNoReset,
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 7. Throttle text in `turn.failed`: MUST be THROTTLE, NEVER QUOTA! (M2-T01)
        ClassificationFixture {
            id: "codex_throttle_exceeded_retry_limit_429_turn_failed".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.2 & M2-T01: exceeded retry limit, last status: 429 Too Many Requests -> THROTTLE".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-th-1"}),
                json!({
                    "type": "turn.failed",
                    "error": {"message": "exceeded retry limit, last status: 429 Too Many Requests"}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Throttle,
            never_classes: vec!["QUOTA".into(), "OK".into()],
        },
        // 8. Throttle text in `error` event: MUST be THROTTLE, NEVER QUOTA!
        ClassificationFixture {
            id: "codex_throttle_exceeded_retry_limit_429_error_event".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.2 & 06-adapters.md §5.1: throttle in error event -> THROTTLE".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "error",
                    "message": "exceeded retry limit, last status: 429 Too Many Requests"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Throttle,
            never_classes: vec!["QUOTA".into(), "OK".into()],
        },
        // 9. Context window exceeded (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "codex_context_window_exceeded".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for Codex context error".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "turn.failed",
                    "codexErrorInfo": "contextWindowExceeded",
                    "message": "input exceeds the context window"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Context,
            never_classes: vec!["OK".into()],
        },
        // 10. Auth failure / token rotation (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "codex_auth_token_rotated".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for Codex auth token rotation".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "error",
                    "message": "Authentication failed: refresh token rotated, please run codex login"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Auth,
            never_classes: vec!["OK".into()],
        },
        // 11. Command denied by approval rule (`fixtures/README.md` §3.3 -> invented)
        ClassificationFixture {
            id: "codex_denied_approval_refused".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3: command refused by approval rule -> DENIED".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({
                    "type": "item.completed",
                    "item": {
                        "type": "command_execution",
                        "command": "cargo test",
                        "status": "approval_denied",
                        "denied": true
                    }
                }),
                json!({"type": "turn.completed"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Denied,
            never_classes: vec!["OK".into()],
        },
        // 12. Safeguard refusal (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "codex_refused_safeguard".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for Codex safeguard refusal".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "turn.failed",
                    "error": {"message": "Request rejected by safety system content_policy"}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Refused,
            never_classes: vec!["OK".into()],
        },
        // 13. Hung
        ClassificationFixture {
            id: "codex_hung_silence".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "06-adapters.md §8: runner stopped silent Codex leg for HUNG".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "thread.started", "thread_id": "th-hang"})
            ),
            raw_stderr: String::new(),
            exit_code: None,
            signal: Some(15),
            stopped_by_harness: Some(StopReason::Hung),
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Hung,
            never_classes: vec!["OK".into()],
        },
        // 14. Clean exit without artifact -> NO_ARTIFACT
        ClassificationFixture {
            id: "codex_no_artifact_clean_exit".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1 & D31: clean exit 0 without result.json -> NO_ARTIFACT".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-noart"}),
                json!({"type": "turn.completed"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::NoArtifact,
            never_classes: vec!["OK".into()],
        },
        // 15. Unknown turn.failed -> ERROR
        ClassificationFixture {
            id: "codex_error_unknown_turn_failed".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1: turn.failed with unmatched text -> ERROR".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "turn.failed",
                    "error": {"message": "internal backend stream interrupted"}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into()],
        },
        // 16. Quoted limit text in assistant message prose is NOT a limit
        ClassificationFixture {
            id: "codex_quoted_limit_prose_not_a_limit".into(),
            provider: ProviderKind::Codex,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "fixtures/README.md §3.3: limit text quoted in agent answer is not a limit".into(),
            raw_stdout: format!(
                "{}\n{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-quote"}),
                json!({
                    "type": "item.completed",
                    "item": {
                        "type": "agent_message",
                        "text": "When Codex hits quota it prints: You've hit your usage limit. Try again at 3:45 PM."
                    }
                }),
                json!({"type": "turn.completed"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["QUOTA".into()],
        },
        // 17. Malformed JSON mid-stream does not crash
        ClassificationFixture {
            id: "codex_malformed_json_mid_stream".into(),
            provider: ProviderKind::Codex,
            tool_version: v,
            origin: FixtureOrigin::Documented,
            origin_note: "fixtures/README.md §3.3: malformed JSON line is counted and skipped".into(),
            raw_stdout: format!(
                "not-valid-json\n{}\n{}\n",
                json!({"type": "thread.started", "thread_id": "th-mal"}),
                json!({"type": "turn.completed"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["ERROR".into()],
        },
    ]
}

fn agy_fixtures(now: DateTime<Utc>) -> Vec<ClassificationFixture> {
    let v = DEFAULT_AGY_VERSION.to_string();
    let agy_quota_delta = Duration::hours(81) + Duration::minutes(51) + Duration::seconds(32);

    let quota_left_probe = vec![
        QuotaProbeRow {
            provider: "agy".into(),
            window: "five_hour".into(),
            used_fraction: Some(0.15),
            resets_at: Some(now + Duration::hours(3)),
            window_duration_secs: Some(5 * 3600),
            source: "agy usage --json".into(),
            observed_at: now,
        },
        QuotaProbeRow {
            provider: "agy".into(),
            window: "week".into(),
            used_fraction: Some(0.20),
            resets_at: Some(now + Duration::days(5)),
            window_duration_secs: Some(7 * 86_400),
            source: "agy usage --json".into(),
            observed_at: now,
        },
    ];

    let quota_exhausted_reset = now + Duration::hours(4);
    let quota_exhausted_probe = vec![QuotaProbeRow {
        provider: "agy".into(),
        window: "five_hour".into(),
        used_fraction: Some(1.0),
        resets_at: Some(quota_exhausted_reset),
        window_duration_secs: Some(5 * 3600),
        source: "agy usage --json".into(),
        observed_at: now,
    }];

    vec![
        // 1. OK with valid artifact
        ClassificationFixture {
            id: "agy_ok_valid_artifact".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §6.1: status SUCCESS with valid result.json and commit".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-ok-1",
                    "status": "SUCCESS",
                    "num_turns": 2,
                    "usage": {"input_tokens": 8000, "output_tokens": 500}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 2. OK parked waiting
        ClassificationFixture {
            id: "agy_ok_parked_waiting".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3 & §8: accepted done with state: waiting".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "conversation_id": "conv-park", "status": "SUCCESS"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: true,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec![],
        },
        // 3. Plan limit text: "Individual quota reached. ... Resets in 81h51m32s."
        ClassificationFixture {
            id: "agy_quota_individual_quota_reached".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.3 & 06-adapters.md §6.1: Individual quota reached. Resets in 81h51m32s.".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-q-1",
                    "status": "ERROR",
                    "error": "Individual quota reached. You have exhausted your Gemini allowance. Resets in 81h51m32s."
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaExactReset(now + agy_quota_delta),
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 4. Bare RESOURCE_EXHAUSTED (code 429) with quota exhausted on probe -> QUOTA(resets_at)
        ClassificationFixture {
            id: "agy_quota_bare_429_exhausted_probe".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Reported,
            origin_note: "EVIDENCE.md §4.3 & 06-adapters.md §3.2: bare 429 confirmed exhausted by probe".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-q-429",
                    "status": "ERROR",
                    "error": "RESOURCE_EXHAUSTED (code 429)",
                    "usage": {"input_tokens": 12000, "output_tokens": 100}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: Some(quota_exhausted_probe),
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaExactReset(quota_exhausted_reset),
            never_classes: vec!["OK".into(), "THROTTLE".into()],
        },
        // 5. Bare RESOURCE_EXHAUSTED (code 429) with no probe -> cautious QUOTA(null)
        ClassificationFixture {
            id: "agy_quota_bare_429_no_probe_cautious".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.2: undecided bare 429 with no probe -> cautious QUOTA(null)".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-q-unk",
                    "status": "ERROR",
                    "error": "RESOURCE_EXHAUSTED (code 429)"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::QuotaNoReset,
            never_classes: vec!["OK".into()],
        },
        // 6. Bare RESOURCE_EXHAUSTED (code 429) with quota left & small context -> THROTTLE (NEVER QUOTA!)
        ClassificationFixture {
            id: "agy_throttle_bare_429_small_context_quota_left".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Reported,
            origin_note: "EVIDENCE.md §4.3 & 06-adapters.md §3.1: bare 429 with quota left on small context -> THROTTLE".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-th-1",
                    "status": "ERROR",
                    "error": "RESOURCE_EXHAUSTED (code 429)",
                    "usage": {"input_tokens": 18000, "output_tokens": 200}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: Some(quota_left_probe.clone()),
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Throttle,
            never_classes: vec!["QUOTA".into(), "CONTEXT".into(), "OK".into()],
        },
        // 7. Bare RESOURCE_EXHAUSTED (code 429) with quota left & large context (195k > 150k) -> CONTEXT (NEVER QUOTA!)
        ClassificationFixture {
            id: "agy_context_bare_429_large_context_quota_left".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Reported,
            origin_note: "EVIDENCE.md §4.3 & 06-adapters.md §6: bare 429 at ~195k input tokens with quota left -> CONTEXT".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-ctx-1",
                    "status": "ERROR",
                    "error": "RESOURCE_EXHAUSTED (code 429)",
                    "usage": {"input_tokens": 195000, "output_tokens": 400}
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: Some(quota_left_probe),
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Context,
            never_classes: vec!["QUOTA".into(), "THROTTLE".into(), "OK".into()],
        },
        // 8. Soft-denied tool call on stderr with exit code 0 & status SUCCESS -> DENIED, NEVER OK! (D31, M2-T01)
        ClassificationFixture {
            id: "agy_denied_soft_denial_stderr_exit_0".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "EVIDENCE.md §4.3, D31, M2-T01: soft-denied tool call exits 0 with notice only on stderr -> DENIED".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-den-1",
                    "status": "SUCCESS",
                    "num_turns": 1,
                    "usage": {"input_tokens": 4000, "output_tokens": 120}
                })
            ),
            raw_stderr: "Warning: tool call soft-denied (shell command requires user approval)\n"
                .into(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true, // DENIED outranks OK even when artifact is valid!
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Denied,
            never_classes: vec!["OK".into(), "NO_ARTIFACT".into()],
        },
        // 9. Auth loss (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "agy_auth_sign_in_lost".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for agy auth loss".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-auth",
                    "status": "ERROR",
                    "error": "UNAUTHENTICATED: OAuth token expired, run agy login"
                })
            ),
            raw_stderr: "Error: not logged in; run agy login\n".into(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Auth,
            never_classes: vec!["OK".into()],
        },
        // 10. Safeguard refusal (`fixtures/README.md` §3.3 OPEN -> invented)
        ClassificationFixture {
            id: "agy_refused_safeguard".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "fixtures/README.md §3.3 OPEN placeholder for agy safeguard refusal".into(),
            raw_stdout: format!(
                "{}\n",
                json!({
                    "type": "result",
                    "conversation_id": "conv-ref",
                    "status": "ERROR",
                    "error": "Response blocked by safety filters (FINISH_REASON: SAFETY)"
                })
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Refused,
            never_classes: vec!["OK".into()],
        },
        // 11. Hung
        ClassificationFixture {
            id: "agy_hung_silence".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Invented,
            origin_note: "06-adapters.md §8: runner stopped silent agy leg for HUNG".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "init", "conversation_id": "conv-hang"})
            ),
            raw_stderr: String::new(),
            exit_code: None,
            signal: Some(15),
            stopped_by_harness: Some(StopReason::Hung),
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Hung,
            never_classes: vec!["OK".into()],
        },
        // 12. Clean status SUCCESS with no result.json -> NO_ARTIFACT (status SUCCESS is NOT proof!)
        ClassificationFixture {
            id: "agy_no_artifact_status_success".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1 & D31: status SUCCESS without result.json -> NO_ARTIFACT".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "conversation_id": "conv-noart", "status": "SUCCESS"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::NoArtifact,
            never_classes: vec!["OK".into()],
        },
        // 13. Status ERROR -> ERROR
        ClassificationFixture {
            id: "agy_error_status_error".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1: status ERROR -> ERROR".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "conversation_id": "conv-e1", "status": "ERROR", "error": "internal crash"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into()],
        },
        // 14. Status INVALID -> ERROR
        ClassificationFixture {
            id: "agy_error_status_invalid".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1: status INVALID -> ERROR".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "conversation_id": "conv-e2", "status": "INVALID"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into(), "NO_ARTIFACT".into()],
        },
        // 15. Status CANCELED (not harness stop) -> ERROR
        ClassificationFixture {
            id: "agy_error_status_canceled".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1: status CANCELED not caused by harness -> ERROR".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "conversation_id": "conv-e3", "status": "CANCELED"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into(), "NO_ARTIFACT".into()],
        },
        // 16. Status INTERRUPTED (not harness stop) -> ERROR
        ClassificationFixture {
            id: "agy_error_status_interrupted".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "06-adapters.md §3.1: status INTERRUPTED not caused by harness -> ERROR".into(),
            raw_stdout: format!(
                "{}\n",
                json!({"type": "result", "conversation_id": "conv-e4", "status": "INTERRUPTED"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Error,
            never_classes: vec!["OK".into(), "NO_ARTIFACT".into()],
        },
        // 17. Quoted limit text in assistant prose is NOT a limit
        ClassificationFixture {
            id: "agy_quoted_limit_prose_not_a_limit".into(),
            provider: ProviderKind::Agy,
            tool_version: v.clone(),
            origin: FixtureOrigin::Documented,
            origin_note: "fixtures/README.md §3.3: limit text quoted in agent answer is not a limit".into(),
            raw_stdout: format!(
                "{}\n{}\n",
                json!({
                    "type": "assistant",
                    "conversation_id": "conv-quote",
                    "text": "The tool emits 'Individual quota reached. Resets in 81h51m32s.' when exhausted."
                }),
                json!({"type": "result", "conversation_id": "conv-quote", "status": "SUCCESS"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["QUOTA".into()],
        },
        // 18. Malformed JSON mid-stream does not crash
        ClassificationFixture {
            id: "agy_malformed_json_mid_stream".into(),
            provider: ProviderKind::Agy,
            tool_version: v,
            origin: FixtureOrigin::Documented,
            origin_note: "fixtures/README.md §3.3: non-JSON line mid-stream is counted and skipped".into(),
            raw_stdout: format!(
                "corrupt-non-json-line\n{}\n",
                json!({"type": "result", "conversation_id": "conv-mal", "status": "SUCCESS"})
            ),
            raw_stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(DEFAULT_AGY_CONTEXT_LIMIT_TOKENS),
            expected: ExpectedEndClass::Ok,
            never_classes: vec!["ERROR".into()],
        },
    ]
}
