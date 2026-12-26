//! `hx supervisor`: runs the supervisor in the foreground until SIGINT or SIGTERM
//! (`01-architecture.md` §8 and §9, `09-owner-controls.md` §3).
//!
//! It registers no vendor: nothing can run a tool as the worker user yet.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use hx_adapters::clock::SystemClock;
use hx_bench::alerts::FileAlertSink;
use hx_bench::common::BenchError;
use hx_bench::host_faults::{NetworkProbe, SystemDiskSpaceProbe, SystemHostClock};
use hx_bench::supervisor::{run_supervisor, Supervisor, SupervisorConfig};
use serde_json::json;
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::m0_tests::find_hx_eval_binary;
use crate::{resolve_eval, resolve_evaluator_id, Cli, CliError};

const NO_VENDOR: &str = "no vendor is registered, so no leg starts: legs cannot run as the \
                         worker user yet; questions, pauses and measures already queued go on; \
                         stop it to use hx measure, hx judge or hx goal";

/// Without a vendor nothing needs the network.
pub(crate) struct NoNetworkNeeded;

impl NetworkProbe for NoNetworkNeeded {
    fn is_online(&self) -> bool {
        true
    }
}

pub(crate) fn run(
    cli: &Cli,
    home: &Path,
    work: Option<&Path>,
    json_mode: bool,
) -> Result<i32, CliError> {
    let home = absolute(home)?;
    let in_home = |name: &str, must_hold: &str| {
        let path = home.join(name);
        path.join(must_hold).exists().then_some(path)
    };
    let pack = setting(cli.pack.as_deref(), "HX_PACK")
        .or_else(|| in_home("pack", "pack.toml"))
        .ok_or_else(|| missing("pack", "--pack DIR", "HX_PACK", "$HX_HOME/pack"))?;
    let repo = setting(cli.repo.as_deref(), "HX_REPO")
        .or_else(|| in_home("source.git", ""))
        .ok_or_else(|| missing("repository", "--repo DIR", "HX_REPO", "$HX_HOME/source.git"))?;
    let work = setting(work, "HX_WORK").ok_or_else(|| {
        CliError::BadArgs(
            "no folder for the legs' working copies: pass --work DIR or set HX_WORK".to_string(),
        )
    })?;

    let git = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--git-dir"])
        .output();
    if !git.is_ok_and(|out| out.status.success()) {
        return Err(CliError::Failed(format!(
            "{} is not a git repository",
            repo.display()
        )));
    }

    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())
            .map_err(|e| CliError::Failed(format!("cannot listen for signals: {e}")))?;
    }

    let log = home.join("log");
    fs::create_dir_all(&log)
        .map_err(|e| CliError::Failed(format!("cannot create {}: {e}", log.display())))?;
    let mut config = SupervisorConfig::new(
        &home,
        absolute(&work)?,
        absolute(&pack)?,
        absolute(&repo)?,
        absolute(&resolve_eval(cli, &home))?,
    );
    config.evaluator_id = resolve_evaluator_id(cli);
    config.eval_binary = find_hx_eval_binary();
    config.require_charter = true;
    let mut supervisor = Supervisor::start_multi(
        config,
        Vec::new(),
        Arc::new(SystemClock),
        Arc::new(SystemHostClock::new()),
        Arc::new(NoNetworkNeeded),
        Arc::new(SystemDiskSpaceProbe),
        FileAlertSink::new(log.join("alerts.jsonl")),
    )
    .map_err(|e| match e {
        BenchError::SupervisorAlreadyRunning => CliError::SupervisorTimeout(
            "another hx command or supervisor holds this home".to_string(),
        ),
        other => CliError::Failed(other.to_string()),
    })?;

    if json_mode {
        println!("{}", json!({"vendors": [], "note": NO_VENDOR}));
    } else {
        println!("{NO_VENDOR}");
    }
    let _ = std::io::stdout().flush();
    run_supervisor(&mut supervisor, &stop).map_err(|e| CliError::Failed(e.to_string()))?;
    Ok(0)
}

fn setting(option: Option<&Path>, variable: &str) -> Option<PathBuf> {
    option
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os(variable).map(PathBuf::from))
        .filter(|p| !p.as_os_str().is_empty())
}

fn missing(what: &str, option: &str, variable: &str, place: &str) -> CliError {
    CliError::BadArgs(format!(
        "no {what}: pass {option}, set {variable}, or put it at {place}"
    ))
}

/// Jobs and working copies run in other folders than this one.
fn absolute(path: &Path) -> Result<PathBuf, CliError> {
    std::path::absolute(path)
        .map_err(|e| CliError::Failed(format!("cannot resolve {}: {e}", path.display())))
}
