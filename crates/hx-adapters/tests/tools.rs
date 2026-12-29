//! How each vendor's tool is started, read, asked about its plan and ended. No vendor tool runs
//! here: `hx-stub` and small scripts stand in for them.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, Local, NaiveTime, TimeDelta, Utc};
use hx_adapters::activity::Activity;
use hx_adapters::agy::{
    ensure_no_forbidden_agy_flags, parse_agy_quota_reset_duration, parse_agy_usage_json,
    AgyAdapter, AgyAdapterConfig,
};
use hx_adapters::claude::{
    ensure_no_bare_flag, parse_claude_limit_reset_text, parse_claude_limit_reset_text_in_tz,
    ClaudeAdapter, ClaudeAdapterConfig,
};
use hx_adapters::codex::{
    ensure_no_forbidden_codex_flags, parse_codex_limit_reset_text, CodexAdapter, CodexAdapterConfig,
};
use hx_adapters::types::{PreflightRefusalReason, QuotaProbeRow, OF_OTHERS};
use hx_adapters::{
    is_process_group_alive, parse_agy_stream, parse_claude_stream, parse_codex_stream, Adapter,
    LegStartSpec, NormalEventKind, ParsedStream, ProviderKind, TestClock,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const VENDORS: [ProviderKind; 3] = [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Agy];
const VERSION: &str = "1.2.3";

fn time(rfc3339: &str) -> DateTime<Utc> {
    rfc3339.parse().unwrap()
}

/// A Sunday.
fn clock() -> TestClock {
    TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap()
}

fn stub() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx-stub"))
}

struct Tool<'a> {
    vendor: ProviderKind,
    binary: PathBuf,
    args: Vec<String>,
    env: &'a [(&'a str, &'a str)],
    signed_in: bool,
}

impl Tool<'_> {
    fn new(vendor: ProviderKind, binary: PathBuf) -> Self {
        let (args, env) = (Vec::new(), &[][..]);
        Tool {
            vendor,
            binary,
            args,
            env,
            signed_in: true,
        }
    }

    /// `hx-stub` with this scenario.
    fn stub(vendor: ProviderKind, folder: &Path, rest: Value) -> Self {
        let mut scenario = json!({"imitates": vendor.as_str(), "tool_version": VERSION});
        let all = scenario.as_object_mut().unwrap();
        all.extend(rest.as_object().unwrap().clone());
        let file = folder.join(format!("{}.json", vendor.as_str()));
        fs::write(&file, scenario.to_string()).unwrap();
        let mut tool = Tool::new(vendor, stub());
        tool.args = vec!["--scenario".into(), file.to_str().unwrap().into()];
        tool
    }

    fn adapter(&self, timeout: Duration) -> Box<dyn Adapter> {
        macro_rules! made {
            ($adapter:ident, $config:ident) => {
                Box::new($adapter::new($config {
                    binary_path: self.binary.clone(),
                    pinned_version: VERSION.to_string(),
                    signed_in: self.signed_in,
                    parent_env_override: Some(
                        self.env
                            .iter()
                            .map(|(k, v)| (k.to_string(), v.to_string()))
                            .collect(),
                    ),
                    extra_args: self.args.clone(),
                    stop_grace_ms: 300,
                    probe_timeout: timeout,
                    clock: Arc::new(clock()),
                    ..$config::default()
                }))
            };
        }
        match self.vendor {
            ProviderKind::Claude => made!(ClaudeAdapter, ClaudeAdapterConfig),
            ProviderKind::Codex => made!(CodexAdapter, CodexAdapterConfig),
            ProviderKind::Agy => made!(AgyAdapter, AgyAdapterConfig),
        }
    }

    fn refusal(&self) -> Option<PreflightRefusalReason> {
        self.adapter(Duration::from_secs(10)).preflight().reason
    }
}

fn session(folder: &Path, name: &str) -> LegStartSpec {
    let clone = folder.join(name);
    fs::create_dir_all(&clone).unwrap();
    // Codex would take a prompt that starts with a dash for a flag.
    fs::write(clone.join("brief.md"), "---\n-do it").unwrap();
    LegStartSpec {
        leg: name.to_string(),
        model: String::new(),
        brief: "brief.md".into(),
        raw_dir: folder.join(format!("{name}-raw")),
        clone,
    }
}

fn script(folder: &Path, name: &str, body: &str) -> PathBuf {
    let file = folder.join(name);
    fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    file
}

fn lines(all: &[Value]) -> String {
    all.iter().map(|l| format!("{l}\n")).collect()
}

fn claude(all: &[Value], stderr: &str) -> ParsedStream {
    parse_claude_stream(&lines(all), stderr, Some(0), None, &clock())
}

fn has(args: &[String], pair: &[&str]) -> bool {
    args.windows(pair.len()).any(|w| w == pair)
}

#[test]
fn each_tool_gets_its_own_arguments() {
    let cfg = ClaudeAdapterConfig::default();
    let args = ClaudeAdapter::build_start_args(&cfg, "do it", "sonnet", "s-1").unwrap();
    assert!(has(&args, &["-p", "do it"]) && has(&args, &["--session-id", "s-1"]));
    assert!(has(&args, &["--output-format", "stream-json", "--verbose"]));
    assert!(has(&args, &["--model", "sonnet"]));
    assert!(has(&args, &["--permission-prompts", "none"]));

    let cfg = CodexAdapterConfig::default();
    let prompt = "---\ntitle: x\n---\n-a point";
    let args = CodexAdapter::build_start_args(&cfg, prompt, "a-model").unwrap();
    assert_eq!(args[0], "exec");
    assert!(args.contains(&"--json".to_string()) && has(&args, &["--model", "a-model"]));
    assert!(args.ends_with(&["--".to_string(), prompt.to_string()]));

    let cfg = AgyAdapterConfig::default();
    let args = AgyAdapter::build_start_args(&cfg, "do it", "gemini-2.5-pro").unwrap();
    assert!(has(&args, &["-p", "do it"]) && has(&args, &["--output-format", "stream-json"]));
    assert!(has(&args, &["--model", "gemini-2.5-pro"]));
    // Also a model of another vendor, by the name that it was given.
    let args = AgyAdapter::build_start_args(&cfg, "do it", "claude-x").unwrap();
    assert!(has(&args, &["--model", "claude-x"]));
}

#[test]
fn some_flags_are_never_given() {
    let refused = |check: fn(&[String]) -> hx_adapters::error::Result<()>, flags: &[&str]| {
        for flag in flags {
            assert!(check(&[flag.to_string()]).is_err(), "{flag}");
        }
        check(&["--verbose".to_string()]).unwrap();
    };
    refused(ensure_no_bare_flag, &["--bare", "--bare=1"]);
    let codex = ["--cloud", "--env=prod", "--full-auto", "--trust", "--bare"];
    refused(ensure_no_forbidden_codex_flags, &codex);
    let agy = ["acp", "--bare", "--enable-telemetry"];
    refused(ensure_no_forbidden_agy_flags, &agy);

    // The stand-in notices it too, so no other test can miss it.
    let out = Command::new(stub()).arg("--bare").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_session_never_gets_an_api_key() {
    let env = ClaudeAdapter::build_env(&ClaudeAdapterConfig::default());
    let env = env.unwrap();
    assert_eq!(env["CLAUDE_CODE_RETRY_WATCHDOG"], "1");
    assert!(env.contains_key("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS"));
    // No limit on the time that it waits for its helpers.
    assert_eq!(env["CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS"], "0");
    // It is billed also while the plan has room.
    assert_eq!(env["CLAUDE_CODE_DISABLE_FAST_MODE"], "1");

    let extra_env = BTreeMap::from([("OPENAI_API_KEY".to_string(), "placeholder".to_string())]);
    macro_rules! is_refused {
        ($adapter:ident, $config:ident) => {
            let extra_env = extra_env.clone();
            let cfg = $config {
                extra_env,
                ..Default::default()
            };
            assert!($adapter::build_env(&cfg).is_err());
        };
    }
    is_refused!(ClaudeAdapter, ClaudeAdapterConfig);
    is_refused!(CodexAdapter, CodexAdapterConfig);
    is_refused!(AgyAdapter, AgyAdapterConfig);
}

#[test]
fn what_keeps_a_session_from_starting() {
    let dir = TempDir::new().unwrap();
    for vendor in VENDORS {
        let ok = || Tool::stub(vendor, dir.path(), json!({}));
        assert_eq!(ok().refusal(), None, "{vendor}");

        let mut tool = ok();
        tool.env = &[("OPENAI_API_KEY", "placeholder")];
        let adapter = tool.adapter(Duration::from_secs(10));
        let checked = adapter.preflight();
        assert_eq!(checked.reason, Some(PreflightRefusalReason::ApiKeyPresent));
        // Its name, never what is in it.
        assert_eq!(checked.detail.as_deref(), Some("OPENAI_API_KEY"));
        assert!(adapter.start(&session(dir.path(), "refused")).is_err());
        assert!(!dir.path().join("refused-raw").exists());

        let mut tool = ok();
        tool.signed_in = false;
        assert_eq!(tool.refusal(), Some(PreflightRefusalReason::NotSignedIn));

        let mut tool = ok();
        tool.args.push("--bare".to_string());
        let bare = Some(PreflightRefusalReason::BareFlagForbidden);
        assert_eq!(tool.refusal(), bare);

        let tool = Tool::stub(vendor, dir.path(), json!({"tool_version": "9.9.9"}));
        let changed = Some(PreflightRefusalReason::VersionChanged);
        assert_eq!(tool.refusal(), changed);

        let tool = Tool::new(vendor, dir.path().join("nothing"));
        assert_eq!(tool.refusal(), Some(PreflightRefusalReason::BinaryMissing));
    }
}

#[test]
fn a_tool_that_does_not_answer_is_given_up() {
    let dir = TempDir::new().unwrap();
    let slow = script(dir.path(), "slow", "sleep 30");
    std::thread::scope(|all| {
        for vendor in VENDORS {
            let adapter = Tool::new(vendor, slow.clone()).adapter(Duration::from_millis(200));
            all.spawn(move || {
                let start = Instant::now();
                assert!(!adapter.preflight().ok, "{vendor}");
                let error = adapter.probe_quota().unwrap_err().to_string();
                assert!(error.contains("timed out"), "{vendor}: {error}");
                assert!(start.elapsed() < Duration::from_secs(10), "{vendor}");
            });
        }
    });
}

#[test]
fn each_tool_says_what_is_left_of_the_plan() {
    let dir = TempDir::new().unwrap();
    let reset = "2027-01-17T00:00:00Z";
    for vendor in VENDORS {
        let (window, read_as) = match vendor {
            ProviderKind::Claude => ("weekly_all", "weekly_all"),
            _ => ("weekly", "week"),
        };
        let quota = json!([{"window": window, "used_fraction": 0.42, "resets_at": reset}]);
        let tool = Tool::stub(vendor, dir.path(), json!({"quota": quota}));
        let mut rows = tool.adapter(Duration::from_secs(10)).probe_quota().unwrap();
        // That of the models of other vendors, all used up, is kept apart.
        rows.retain(|row| row.window != format!("{OF_OTHERS}week"));
        let [row] = &rows[..] else {
            panic!("{vendor}: {rows:?}");
        };
        assert!((row.used_fraction.unwrap() - 0.42).abs() < 1e-9, "{vendor}");
        assert_eq!(row.resets_at, Some(time(reset)), "{vendor}");
        assert_eq!(row.window, read_as, "{vendor}");
    }
}

#[test]
fn a_codex_server_with_a_lot_to_complain_about_still_answers() {
    let dir = TempDir::new().unwrap();
    // More than a pipe holds, before the first answer.
    let body = r#"
head -c 200000 /dev/zero | tr '\0' 'x' >&2
read -r _
echo '{"id":0,"result":{}}'
read -r _
read -r _
echo '{"id":1,"result":{"usedPercent":25.0,"windowDurationMins":10080,"resetsAt":1800000000}}'"#;
    let tool = Tool::new(ProviderKind::Codex, script(dir.path(), "noisy", body));
    let rows = tool.adapter(Duration::from_secs(10)).probe_quota().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].used_fraction, Some(0.25));
}

#[test]
fn the_two_parts_of_an_agy_plan_are_kept_apart() {
    let bucket = |id: &str, left: f64| json!({"id": id, "remaining_fraction": left});
    let unnamed = [
        "opus_weekly",
        "sonnet_5h",
        "haiku_weekly",
        "codex_5h",
        "weekly",
    ];
    let mut unnamed: Vec<_> = unnamed.iter().map(|id| bucket(id, 0.1)).collect();
    unnamed.push(bucket("gemini_five_hour", 0.75));
    let gemini = [bucket("weekly", 0.6), bucket("opus_override", 0.0)];
    let groups = json!([{"id": "", "buckets": unnamed}, {"id": "gemini_pool", "buckets": gemini},
        {"id": "partner_claude", "buckets": [bucket("claude_weekly", 0.0)]}]);
    let said = json!({"command": {"name": "usage", "data": {"groups": groups}}}).to_string();

    let rows = parse_agy_usage_json(&said, time("2027-01-10T14:00:00Z")).unwrap();
    let used = |window: &str| {
        let row = rows.iter().find(|r| r.window == window).unwrap();
        row.used_fraction.unwrap()
    };
    // Those of the models of other vendors say so, and one that names nobody is left out.
    let own = rows.iter().filter(|r| !r.window.starts_with(OF_OTHERS));
    assert_eq!((own.count(), rows.len()), (2, 8), "{rows:?}");
    let used_up = |r: &&QuotaProbeRow| r.used_fraction == Some(1.0);
    let used_up = rows.iter().filter(used_up).map(|r| r.window.as_str());
    let used_up: Vec<_> = used_up.collect();
    assert_eq!(used_up, ["others/opus_override", "others/week"]);
    assert!((used("five_hour") - 0.25).abs() < 1e-9 && (used("week") - 0.4).abs() < 1e-9);
}

#[test]
fn a_session_that_does_not_end_is_ended() {
    let dir = TempDir::new().unwrap();
    std::thread::scope(|all| {
        for vendor in VENDORS {
            for (is_deaf, signal) in [(false, 15), (true, 9)] {
                let folder = dir.path().join(format!("{vendor}-{signal}"));
                all.spawn(move || {
                    fs::create_dir(&folder).unwrap();
                    let steps = json!([{"write": {"path": "ready", "content": ""}}]);
                    let rest =
                        json!({"steps": steps, "hang_forever": true, "ignore_sigterm": is_deaf});
                    let adapter = Tool::stub(vendor, &folder, rest).adapter(Duration::from_secs(10));
                    let spec = session(&folder, "session");
                    let mut handle = adapter.start(&spec).unwrap();
                    let start = Instant::now();
                    while !spec.clone.join("ready").exists() {
                        assert!(start.elapsed() < Duration::from_secs(20), "{vendor}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    assert!(is_process_group_alive(handle.pgid));
                    adapter.stop(&mut handle).unwrap();
                    assert!(!is_process_group_alive(handle.pgid));
                    assert_eq!(handle.signal, Some(signal), "{vendor}");
                    let seen = adapter.events(&handle).unwrap();
                    let is_end = |e: &NormalEventKind| {
                        matches!(e, NormalEventKind::End { signal: Some(s), .. } if *s == signal)
                    };
                    assert!(seen.events.iter().any(|e| is_end(&e.kind)), "{seen:?}");
                });
            }
        }
    });
}

#[test]
fn a_stream_is_read_whatever_is_in_it() {
    let said = "The docs mention: You've hit your weekly limit · resets Mon 12:00am.";
    let text = json!({"type": "assistant", "timestamp": "1999-01-01T00:00:00Z",
        "message": {"content": [{"type": "text", "text": said}],
            "usage": {"input_tokens": 100, "output_tokens": 20}}});
    let good = json!({"type": "result", "subtype": "success", "is_error": false});
    let seen = claude(&[text, good.clone()], "");
    // A limit that is only talked about is none.
    assert!(seen.limit_events().is_empty());
    // The times are those of hx, and nothing is left out of the count.
    let numbers: Vec<_> = seen.events.iter().map(|e| e.n).collect();
    assert_eq!(numbers, [1, 2, 3]);
    let now = time("2027-01-10T14:00:00Z");
    assert!(seen.events.iter().all(|e| e.ts == now));

    let used = json!({"status": "allowed", "utilization": 0.42, "rateLimitType": "seven_day"});
    let raw = format!(
        "not json\n{}",
        lines(&[
            json!({"type": "rate_limit_event", "rate_limit_info": used}),
            json!({"type": "not_known_yet"}),
            good,
        ])
    );
    let seen = parse_claude_stream(&raw, "", Some(0), None, &clock());
    assert_eq!((seen.malformed_lines, seen.unmapped_lines), (1, 1));
    assert_eq!(seen.quota_samples.len(), 1);
    assert_eq!(seen.quota_samples[0].used_fraction, Some(0.42));

    // A result with an error in its name is one, whatever else it says.
    for result in [
        json!({"type": "result", "subtype": "error_max_turns"}),
        json!({"type": "result", "subtype": "error_during_execution", "is_error": false}),
    ] {
        let seen = claude(&[result], "");
        let last = &seen.events.last().unwrap().kind;
        assert!(matches!(last, NormalEventKind::End { is_error: true, .. }));
    }
}

#[test]
fn codex_is_signed_out_only_when_it_says_so() {
    let done = lines(&[json!({"type": "turn.completed"})]);
    let error =
        |stderr: &str| parse_codex_stream(&done, stderr, Some(1), None, &clock()).auth_error;
    let harmless = "INFO read the sign-in from ~/.codex/auth.json\nDEBUG refresh token valid\n";
    assert_eq!(error(harmless), None);
    for said in [
        "ERROR: failed to read auth.json: file missing",
        "auth.json is corrupt or invalid",
        "refresh token expired (401 unauthorized)",
        "refresh token denied by server",
    ] {
        assert!(error(said).is_some(), "{said}");
    }
}

#[test]
fn a_tool_call_that_agy_refused_is_seen_although_it_ends_well() {
    let done = lines(&[json!({"type": "result", "status": "SUCCESS"})]);
    let refused = |stderr: &str| {
        let seen = parse_agy_stream(&done, stderr, Some(0), None, &clock());
        let is_refused =
            |e: &NormalEventKind| matches!(e, NormalEventKind::Tool { denied: true, .. });
        seen.events.iter().any(|e| is_refused(&e.kind))
    };
    assert!(refused("tool call denied: run_command requires approval\n"));
    assert!(!refused("all is well\n"));
}

#[test]
fn when_a_limit_resets_is_read_from_the_words() {
    let now = time("2027-01-10T14:00:00Z");
    let session = |at: &str| format!("You've hit your session limit · resets {at}");
    let week = "You've hit your weekly limit · resets Mon 12:00am UTC";
    let quarter = Some(time("2027-01-10T15:45:00Z"));
    for (said, reset) in [
        (session("3:45pm UTC"), quarter),
        (session("3:45 pm UTC"), quarter),
        (week.to_string(), Some(time("2027-01-11T00:00:00Z"))),
    ] {
        assert_eq!(parse_claude_limit_reset_text(&said, now), reset, "{said}");
    }

    // Without a zone it is the time of this computer.
    let west = FixedOffset::west_opt(8 * 3600).unwrap();
    for (at, reset) in [
        ("3:45 pm", "2027-01-10T23:45:00Z"),
        ("11:00 am", "2027-01-10T19:00:00Z"),
    ] {
        let read = parse_claude_limit_reset_text_in_tz(&session(at), now, &west);
        assert_eq!(read, Some(time(reset)), "{at}");
    }
    let here = parse_claude_limit_reset_text(&session("3:45pm"), now).unwrap();
    assert!(here > now);
    let quarter = NaiveTime::from_hms_opt(15, 45, 0).unwrap();
    assert_eq!(here.with_timezone(&Local).time(), quarter);

    let said = "Individual quota reached. Resets in 81h51m32s.";
    let left = TimeDelta::seconds(81 * 3600 + 51 * 60 + 32);
    assert_eq!(parse_agy_quota_reset_duration(said, now), Some(now + left));
    for (said, reset) in [
        (
            "Limit reached. Try again in 2h5m.",
            Some("2027-01-10T16:05:00Z"),
        ),
        (
            "Limit reached, resets at 2027-01-12T00:00:00Z",
            Some("2027-01-12T00:00:00Z"),
        ),
        ("nothing about a limit", None),
    ] {
        assert_eq!(
            parse_codex_limit_reset_text(said, now),
            reset.map(time),
            "{said}"
        );
    }
}

#[test]
fn a_time_sent_as_data_is_kept_beside_the_one_in_the_words() {
    let exact = time("2027-01-11T08:00:00Z");
    let limit = json!({"resets_at": exact.timestamp(), "rate_limit_type": "seven_day"});
    let retry = json!({"type": "system", "subtype": "api_retry", "error": "rate_limit",
        "usage_limit": limit});
    let result = json!({"type": "result", "subtype": "success", "is_error": true,
        "result": "You've hit your weekly limit · resets Mon 12:00am"});
    let seen = claude(&[retry, result], "");
    assert_eq!(seen.limit_events().len(), 2);
    assert!(seen
        .quota_samples
        .iter()
        .any(|s| s.resets_at == Some(exact)));
}

/// As the vendors document it: nobody here has seen a change on a real stream.
#[test]
fn a_stream_says_which_model_answered() {
    let init = |model: &str| json!({"type": "system", "subtype": "init", "model": model});
    let says = |model: &str| json!({"type": "assistant", "parent_tool_use_id": null, "message": {"model": model, "content": []}});
    let helper = json!({"type": "assistant", "parent_tool_use_id": "u1", "message": {"model": "small-5", "content": []}});
    let refused = json!({"type": "system", "subtype": "model_refusal_fallback",
        "original_model": "big-5-6", "fallback_model": "big-4-8"});
    let scoped = |scope: &str| {
        let mut line = refused.clone();
        line["scope"] = json!(scope);
        line
    };
    let item = |kind: &str, text: &str| json!({"type": "item.completed", "item": {"type": kind, "message": text, "text": text}});
    let rerouted = "model rerouted: gpt-9 -> gpt-8-mini (HighRiskCyberActivity)";
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    for (vendor, lines, first, other) in [
        (claude, vec![says("<synthetic>")], None, None),
        (
            claude,
            vec![
                init("big-5-6[1m]"),
                says("big-5-6"),
                helper,
                scoped("local"),
            ],
            Some("big-5-6[1m]"),
            None,
        ),
        (
            claude,
            vec![init("big-5"), says("big-5-20261101")],
            Some("big-5"),
            None,
        ),
        // It stays another one, also when the first comes back.
        (
            claude,
            vec![init("big-5-6"), says("big-5-5"), says("big-5-6")],
            Some("big-5-6"),
            Some("big-5-5"),
        ),
        (
            claude,
            vec![init("big-5-6"), refused.clone(), says("big-4-8")],
            Some("big-5-6"),
            Some("big-4-8"),
        ),
        (
            claude,
            vec![init("big-5-6"), scoped("session")],
            Some("big-5-6"),
            Some("big-4-8"),
        ),
        (claude, vec![refused], Some("big-5-6"), Some("big-4-8")),
        (
            claude,
            vec![json!({"type": "system", "subtype": "model_refusal_fallback"})],
            None,
            None,
        ),
        (
            codex,
            vec![item("error", rerouted)],
            Some("gpt-9"),
            Some("gpt-8-mini"),
        ),
        (codex, vec![item("agent_message", rerouted)], None, None),
        (
            codex,
            vec![item("error", "model rerouted: "), item("error", "no")],
            None,
            None,
        ),
        (ProviderKind::Agy, vec![init("big-5-6")], None, None),
    ] {
        let raw = self::lines(&lines);
        let seen = match vendor {
            ProviderKind::Claude => parse_claude_stream(&raw, "", Some(0), None, &clock()),
            ProviderKind::Codex => parse_codex_stream(&raw, "", Some(0), None, &clock()),
            ProviderKind::Agy => parse_agy_stream(&raw, "", Some(0), None, &clock()),
        };
        let models = (seen.models.first.as_deref(), seen.models.other.as_deref());
        assert_eq!(models, (first, other), "{raw}");
        // A window that looks on while it goes on sees the same.
        let mut activity = Activity::new(vendor);
        raw.lines().for_each(|line| activity.take(line));
        assert_eq!(activity.models, seen.models);
    }
}
