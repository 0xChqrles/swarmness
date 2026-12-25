//! `hx-stub` — deterministic stub vendor CLI for M1 tests (M1-04, `06-adapters.md` §9).
//!
//! Behaves like an official vendor CLI (`claude`, `codex`, `agy`) without ever contacting
//! a network or model: supports `--version`, `--quota-probe`, `-p <prompt>`, `--resume <id>`,
//! stream replay, clone file writes/patches, `./ask` invocations, silent hangs, and
//! ignoring `SIGTERM` (M1-T02). Strictly refuses `--bare` (D30).

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::thread;
use std::time::Duration;

use hx_adapters::stub::{StubPatch, StubScenario, StubWriteFile};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    // Enforce D30 even in the stub tool: `--bare` is strictly forbidden.
    if args
        .iter()
        .any(|a| a == "--bare" || a.starts_with("--bare="))
    {
        eprintln!("hx-stub: --bare is forbidden by D30");
        process::exit(2);
    }

    let mut scenario_path: Option<PathBuf> = env::var_os("HX_STUB_SCENARIO").map(PathBuf::from);
    let mut resume_scenario_path: Option<PathBuf> =
        env::var_os("HX_STUB_RESUME_SCENARIO").map(PathBuf::from);
    let mut show_version = false;
    let mut quota_probe = false;
    let mut is_resume = false;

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
            "--resume" => {
                is_resume = true;
                idx += 2;
            }
            // Accept standard vendor CLI flags silently.
            "-p"
            | "--output-format"
            | "--permission-mode"
            | "--permission-prompts"
            | "--session-id"
            | "--model"
            | "--disallowedTools"
            | "--sandbox"
            | "--conversation" => {
                idx += 2;
            }
            "--verbose" | "--json" => {
                idx += 1;
            }
            _ => {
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

    if quota_probe {
        let rows: Vec<serde_json::Value> = scenario
            .quota
            .iter()
            .map(|q| {
                serde_json::json!({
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
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }

        if let Some(line) = &step.stderr {
            let mut err = io::stderr().lock();
            let _ = writeln!(err, "{line}");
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
