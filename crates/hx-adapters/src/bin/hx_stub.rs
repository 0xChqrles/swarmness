//! `hx-stub` stands in for `claude`, `codex` and `agy` in tests: no network and no model. It plays
//! a scenario, and answers `--version` and what each tool is asked about the limits of its plan.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::{env, fs, process, thread};

use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

/// The file after `--scenario`.
#[derive(Deserialize)]
struct Scenario {
    /// The tool that it stands in for.
    imitates: String,
    tool_version: String,
    #[serde(default)]
    quota: Vec<Quota>,
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    exit_code: i32,
    #[serde(default)]
    ignore_sigterm: bool,
    /// It stays, silent, until it is ended.
    #[serde(default)]
    hang_forever: bool,
}

#[derive(Deserialize)]
struct Quota {
    window: String,
    used_fraction: f64,
    resets_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct Step {
    stdout: Option<String>,
    stderr: Option<String>,
    write: Option<WriteFile>,
}

#[derive(Deserialize)]
struct WriteFile {
    path: PathBuf,
    content: String,
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let own = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let has = |flag: &str| args[..own].iter().any(|a| a == flag);
    if has("--bare") {
        fail("--bare is forbidden");
    }
    let file = args.iter().position(|a| a == "--scenario");
    let file = file.and_then(|at| args.get(at + 1));
    let Some(file) = file else {
        fail("--scenario <file> is missing");
    };
    let scenario = fs::read(file).and_then(|raw| Ok(serde_json::from_slice::<Scenario>(&raw)?));
    let scenario = scenario.unwrap_or_else(|e| fail(&format!("{file}: {e}")));

    if has("--version") {
        println!("{} ({}-stub)", scenario.tool_version, scenario.imitates);
    } else if has("/usage") {
        claude_usage(&scenario);
    } else if has("app-server") {
        codex_app_server(&scenario);
    } else if has("usage") {
        agy_usage(&scenario);
    } else {
        play(&scenario);
    }
}

fn fail(why: &str) -> ! {
    eprintln!("hx-stub: {why}");
    process::exit(2);
}

fn play(scenario: &Scenario) {
    if scenario.ignore_sigterm {
        extern "C" {
            fn signal(sig: i32, handler: usize) -> usize;
        }
        // SAFETY: `signal(SIGTERM, SIG_IGN)`, before anything else runs here.
        unsafe { signal(15, 1) };
    }
    for step in &scenario.steps {
        if let Some(WriteFile { path, content }) = &step.write {
            let folder = path.parent().map_or(Ok(()), fs::create_dir_all);
            if let Err(e) = folder.and_then(|()| fs::write(path, content)) {
                fail(&format!("{}: {e}", path.display()));
            }
        }
        if let Some(line) = &step.stdout {
            println!("{line}");
        }
        if let Some(line) = &step.stderr {
            eprintln!("{line}");
        }
    }
    let _ = io::stdout().flush();
    if scenario.hang_forever {
        loop {
            thread::park();
        }
    }
    process::exit(scenario.exit_code);
}

/// `claude -p /usage`
fn claude_usage(scenario: &Scenario) {
    let limit = |q: &Quota| {
        json!({"kind": q.window, "percent": q.used_fraction * 100.0, "resets_at": q.resets_at,
            "scope": null})
    };
    let limits: Vec<Value> = scenario.quota.iter().map(limit).collect();
    let report = json!({"rate_limits": {"limits": limits, "extra_usage": {"is_enabled": false}}});
    println!("{}", json!({"type": "system", "usage_report": report}));
}

/// `codex app-server` for `account/rateLimits/read`. Like the real one it refuses every request
/// before `initialize` and `initialized`.
fn codex_app_server(scenario: &Scenario) {
    let (mut is_greeted, mut is_ready) = (false, false);
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(asked) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = &asked["id"];
        match asked["method"].as_str().unwrap_or_default() {
            "initialize" => {
                is_greeted = true;
                println!("{}", json!({"id": id, "result": {"userAgent": "hx-stub"}}));
            }
            "initialized" => is_ready = is_greeted,
            _ if !is_ready => {
                let error = json!({"code": -32600, "message": "Not initialized"});
                println!("{}", json!({"id": id, "error": error}));
            }
            "account/rateLimits/read" => {
                let limit = |q: &Quota| {
                    json!({"window": q.window, "usedPercent": q.used_fraction * 100.0,
                        "windowDurationMins": 10_080,
                        "resetsAt": q.resets_at.map(|at| at.timestamp())})
                };
                let limits: Vec<Value> = scenario.quota.iter().map(limit).collect();
                println!("{}", json!({"id": id, "result": {"rateLimits": limits}}));
                break;
            }
            other => fail(&format!("{other} was not expected")),
        }
    }
}

/// `agy usage --json`, with the pool for the models of other vendors in it, which is used up.
fn agy_usage(scenario: &Scenario) {
    let bucket = |q: &Quota| {
        json!({"id": format!("gemini_{}", q.window), "remaining_fraction": 1.0 - q.used_fraction,
            "reset_time": q.resets_at})
    };
    let buckets: Vec<Value> = scenario.quota.iter().map(bucket).collect();
    let used_up = json!({"id": "claude_weekly", "remaining_fraction": 0.0,
        "reset_time": Utc::now() + TimeDelta::days(5)});
    let groups = json!([{"id": "gemini_pool", "buckets": buckets},
        {"id": "third_party_claude_pool", "buckets": [used_up]}]);
    println!(
        "{}",
        json!({"command": {"name": "usage", "data": {"groups": groups}}})
    );
}
