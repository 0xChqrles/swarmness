//! `hx-stub` — deterministic stub vendor CLI for M1 & M2 tests (`06-adapters.md` §9).
//!
//! Behaves like an official vendor CLI (`claude`, `codex`, `agy`) without ever contacting
//! a network or model:
//! - Claude: `--version`, `--quota-probe`, `-p <prompt>`, `--resume <id>`, stream replay
//! - Codex: `exec --json --sandbox workspace-write <prompt>`, `exec resume <id> <msg>`,
//!   `app-server` (JSON-RPC `account/rateLimits/read`)
//! - Antigravity (`agy`): `-p <prompt> --output-format stream-json [--conversation <id>] [--no-server]`,
//!   `usage --json` (native `command.data.groups[].buckets[]` shape)
//! - Clone file writes/patches, `./ask` invocations, silent hangs, ignoring `SIGTERM` (M1-T02),
//!   and template substitutions (`{{PROMPT}}`, `{{UNIQUE_CONV_ID}}`, `{{CROSS_TALK_TEXT}}`)
//!   for M2-T04 two-process marker isolation testing.
//! - Strictly refuses `--bare` (D30).

use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde_json::{json, Value};

use hx_adapters::claude::parse_timestamp_or_relative;
use hx_adapters::stub::{StubPatch, StubScenario, StubWriteFile};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    // Enforce D30 even in the stub tool: `--bare` is strictly forbidden as a CLI flag
    // (before any `--` end-of-options separator).
    let flag_slice = match args.iter().position(|a| a == "--") {
        Some(pos) => &args[..pos],
        None => &args[..],
    };
    if flag_slice
        .iter()
        .any(|a| a == "--bare" || a.starts_with("--bare="))
    {
        eprintln!("hx-stub: --bare is forbidden by D30");
        process::exit(2);
    }

    let mut scenario_path: Option<PathBuf> = env::var_os("HX_STUB_SCENARIO").map(PathBuf::from);
    let mut resume_scenario_path: Option<PathBuf> =
        env::var_os("HX_STUB_RESUME_SCENARIO").map(PathBuf::from);
    let mut cross_talk_file: Option<PathBuf> =
        env::var_os("HX_STUB_CROSS_TALK_FILE").map(PathBuf::from);
    let mut show_version = false;
    let mut quota_probe = false;
    let mut codex_app_server = false;
    let mut agy_usage = false;
    let mut is_resume = false;
    let mut captured_prompt: Option<String> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--version" | "-V" => {
                show_version = true;
                idx += 1;
            }
            "--quota-probe" => {
                quota_probe = true;
                idx += 1;
            }
            "app-server" => {
                codex_app_server = true;
                idx += 1;
            }
            "usage" => {
                agy_usage = true;
                idx += 1;
            }
            "resume" => {
                is_resume = true;
                // Skip `<SESSION_ID>` positional argument if present.
                idx += 2;
            }
            "exec" => {
                idx += 1;
            }
            "--scenario" => {
                idx += 1;
                if idx < args.len() {
                    scenario_path = Some(PathBuf::from(&args[idx]));
                    idx += 1;
                }
            }
            "--resume-scenario" => {
                idx += 1;
                if idx < args.len() {
                    resume_scenario_path = Some(PathBuf::from(&args[idx]));
                    idx += 1;
                }
            }
            "--cross-talk-file" => {
                idx += 1;
                if idx < args.len() {
                    cross_talk_file = Some(PathBuf::from(&args[idx]));
                    idx += 1;
                }
            }
            "--resume" | "--conversation" => {
                is_resume = true;
                idx += 2;
            }
            "-p" => {
                idx += 1;
                if idx < args.len() {
                    captured_prompt = Some(args[idx].clone());
                    idx += 1;
                }
            }
            // Accept standard vendor CLI flags taking a value.
            "--output-format"
            | "--permission-mode"
            | "--permission-prompts"
            | "--session-id"
            | "--model"
            | "--disallowedTools"
            | "--sandbox"
            | "-c"
            | "--effort"
            | "--print-timeout"
            | "--output-schema"
            | "-o" => {
                idx += 2;
            }
            "--verbose"
            | "--json"
            | "--no-server"
            | "--dangerously-skip-permissions"
            | "--dangerously-bypass-approvals-and-sandbox"
            | "--skip-git-repo-check" => {
                idx += 1;
            }
            "--" => {
                idx += 1;
                if idx < args.len() && captured_prompt.is_none() {
                    captured_prompt = Some(args[idx].clone());
                }
                break;
            }
            other => {
                if !other.starts_with('-') && captured_prompt.is_none() {
                    captured_prompt = Some(other.to_string());
                }
                idx += 1;
            }
        }
    }

    let selected_path = if is_resume {
        resume_scenario_path.or(scenario_path)
    } else {
        scenario_path
    };

    let Some(path) = selected_path else {
        eprintln!("hx-stub: missing --scenario <path> (or HX_STUB_SCENARIO)");
        process::exit(2);
    };

    let scenario = match StubScenario::load_from_path(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("hx-stub: failed to load scenario {}: {e}", path.display());
            process::exit(2);
        }
    };

    if show_version {
        println!("{} ({}-stub)", scenario.tool_version, scenario.imitates);
        process::exit(0);
    }

    if scenario.imitates == "claude" && captured_prompt.as_deref() == Some("/usage") {
        print_claude_usage(&scenario);
        process::exit(0);
    }

    if codex_app_server {
        run_codex_app_server(&scenario);
        process::exit(0);
    }

    if agy_usage {
        print_agy_usage_json(&scenario);
        process::exit(0);
    }

    if quota_probe {
        let rows: Vec<Value> = scenario
            .quota
            .iter()
            .map(|q| {
                json!({
                    "provider": scenario.imitates,
                    "window": q.window,
                    "used_fraction": q.used_fraction,
                    "resets_at": q.resets_at,
                    "window_duration_secs": q.window_duration_secs,
                    "source": q.source.as_deref().unwrap_or("stub_scenario"),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string(&rows).expect("serialize stub quota")
        );
        process::exit(0);
    }

    if scenario.ignore_sigterm {
        install_sigterm_ignore();
    }

    let time_scale: f64 = env::var("HX_STUB_TIME_SCALE")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(1.0);

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let unique_conv_id = format!("conv-{}-{nanos}", process::id());
    let prompt_text = captured_prompt.unwrap_or_default();

    // Optional deterministic cross-talk simulator for M2-T04 negative test.
    let cross_talk_text = if let Some(ct_path) = &cross_talk_file {
        let prev = fs::read_to_string(ct_path).unwrap_or_default();
        let _ = fs::write(ct_path, &prompt_text);
        prev
    } else {
        String::new()
    };

    for step in &scenario.steps {
        sleep_scaled(step.after_ms, time_scale);

        if let Some(write_op) = &step.write {
            if let Err(e) = apply_write(&cwd, write_op) {
                eprintln!("hx-stub: write failed: {e}");
                process::exit(1);
            }
        }

        if let Some(patch_op) = &step.patch {
            if let Err(e) = apply_patch(&cwd, patch_op) {
                eprintln!("hx-stub: patch failed: {e}");
                process::exit(1);
            }
        }

        if let Some(ask_op) = &step.ask {
            let bin = ask_op.binary.clone().unwrap_or_else(|| cwd.join("ask"));
            let status = Command::new(&bin)
                .arg(&ask_op.verb)
                .args(&ask_op.args)
                .current_dir(&cwd)
                .status();
            if let Err(e) = status {
                eprintln!("hx-stub: ./ask execution failed ({}): {e}", bin.display());
            }
        }

        if let Some(line) = &step.stdout {
            let rendered = render_template(line, &prompt_text, &unique_conv_id, &cross_talk_text);
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{rendered}");
            let _ = out.flush();
        }

        if let Some(line) = &step.stderr {
            let rendered = render_template(line, &prompt_text, &unique_conv_id, &cross_talk_text);
            let mut err = io::stderr().lock();
            let _ = writeln!(err, "{rendered}");
            let _ = err.flush();
        }

        if let Some(ms) = step.sleep_ms {
            sleep_scaled(ms, time_scale);
        }
    }

    if scenario.hang_forever {
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    }

    process::exit(scenario.exit_code.unwrap_or(0));
}

fn render_template(raw: &str, prompt: &str, unique_conv_id: &str, cross_talk: &str) -> String {
    let escaped_prompt = escape_json_inner(prompt);
    let escaped_ct = escape_json_inner(cross_talk);
    raw.replace("{{PROMPT}}", &escaped_prompt)
        .replace("{{UNIQUE_CONV_ID}}", unique_conv_id)
        .replace("{{CROSS_TALK_TEXT}}", &escaped_ct)
}

fn escape_json_inner(s: &str) -> String {
    let quoted = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    quoted
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(s)
        .to_string()
}

/// Simulates `codex app-server` JSON-RPC for `account/rateLimits/read` (`06-adapters.md` §5.2).
/// Like the real one it refuses every request before `initialize` and `initialized`.
fn run_codex_app_server(scenario: &StubScenario) {
    let stdin = io::stdin();
    let now = Utc::now();
    let mut greeted = false;
    let mut ready = false;
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned().unwrap_or(json!(1));
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "account/rateLimitResetCredit/consume" {
            eprintln!(
                "hx-stub: account/rateLimitResetCredit/consume is forbidden by 06-adapters.md §5.2"
            );
            process::exit(99);
        }
        if method == "initialize" {
            greeted = true;
            println!("{}", json!({"id": id, "result": {"userAgent": "hx-stub"}}));
            continue;
        }
        if method == "initialized" {
            ready = greeted;
            continue;
        }
        if !ready {
            println!(
                "{}",
                json!({"id": id, "error": {"code": -32600, "message": "Not initialized"}})
            );
            continue;
        }
        if method == "account/rateLimits/read" {
            let rate_limits: Vec<Value> = scenario
                .quota
                .iter()
                .map(|q| {
                    let resets_at = q
                        .resets_at
                        .as_ref()
                        .and_then(|v| parse_timestamp_or_relative(v, now))
                        .map(|dt| dt.timestamp());
                    let used_percent = q.used_fraction.map(|u| u * 100.0);
                    let window_mins = q.window_duration_secs.map(|s| s / 60).unwrap_or(10_080);
                    json!({
                        "window": q.window,
                        "usedPercent": used_percent,
                        "windowDurationMins": window_mins,
                        "resetsAt": resets_at,
                        "rateLimitReachedType": if q.used_fraction.is_some_and(|u| u >= 1.0) { Some(q.window.as_str()) } else { None },
                    })
                })
                .collect();
            let resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "rateLimits": rate_limits
                }
            });
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{}", serde_json::to_string(&resp).unwrap());
            let _ = out.flush();
            break;
        }
    }
}

/// Prints the answer to `claude -p "/usage"` with the quota of the scenario.
fn print_claude_usage(scenario: &StubScenario) {
    let now = chrono::Utc::now();
    let limits: Vec<Value> = scenario
        .resolve_quota(now)
        .iter()
        .map(|q| {
            json!({"kind": q.window, "percent": q.used_fraction.map(|u| u * 100.0),
                "resets_at": q.resets_at, "scope": null})
        })
        .collect();
    let report = json!({"rate_limits": {"limits": limits, "extra_usage": {"is_enabled": false}}});
    println!("{}", json!({"type": "system", "usage_report": report}));
}

/// Prints `agy usage --json` native shape (`command.data.groups[].buckets[]`, `06-adapters.md` §6.2),
/// including a non-Gemini partner group to verify Gemini-pool filtering in tests!
fn print_agy_usage_json(scenario: &StubScenario) {
    let now = Utc::now();
    let buckets: Vec<Value> = scenario
        .quota
        .iter()
        .map(|q| {
            let remaining = q.used_fraction.map(|u| (1.0 - u).clamp(0.0, 1.0));
            let reset_time = q
                .resets_at
                .as_ref()
                .and_then(|v| parse_timestamp_or_relative(v, now))
                .map(|dt| dt.to_rfc3339());
            json!({
                "id": format!("gemini_{}", q.window),
                "remaining_fraction": remaining,
                "reset_time": reset_time,
            })
        })
        .collect();

    let payload = json!({
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "id": "gemini_pool",
                        "buckets": buckets
                    },
                    {
                        "id": "third_party_claude_pool",
                        "buckets": [
                            {
                                "id": "claude_weekly",
                                "remaining_fraction": 0.0,
                                "reset_time": (now + chrono::Duration::days(5)).to_rfc3339()
                            }
                        ]
                    }
                ]
            }
        }
    });
    println!("{}", serde_json::to_string(&payload).unwrap());
}

fn sleep_scaled(ms: u64, scale: f64) {
    if ms == 0 || scale <= 0.0 {
        return;
    }
    let scaled = ((ms as f64) * scale).round() as u64;
    if scaled > 0 {
        thread::sleep(Duration::from_millis(scaled));
    }
}

fn apply_write(cwd: &Path, op: &StubWriteFile) -> io::Result<()> {
    let dest = cwd.join(&op.path);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(content) = &op.content {
        fs::write(&dest, content)?;
    } else if let Some(from) = &op.from {
        fs::copy(from, &dest)?;
    }
    Ok(())
}

fn apply_patch(cwd: &Path, op: &StubPatch) -> io::Result<()> {
    let dest = cwd.join(&op.path);
    let mut content = if dest.exists() {
        fs::read_to_string(&dest)?
    } else {
        String::new()
    };
    if let (Some(from), Some(to)) = (&op.replace_from, &op.replace_to) {
        content = content.replace(from, to);
    }
    if let Some(append) = &op.append {
        content.push_str(append);
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, content)
}

#[cfg(unix)]
fn install_sigterm_ignore() {
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    const SIGTERM: i32 = 15;
    const SIG_IGN: usize = 1;
    // SAFETY: Standard POSIX `signal(SIGTERM, SIG_IGN)` used exclusively in the test stub
    // to exercise M1-T02 SIGTERM -> SIGKILL escalation.
    unsafe {
        let _ = signal(SIGTERM, SIG_IGN);
    }
}

#[cfg(not(unix))]
fn install_sigterm_ignore() {}
