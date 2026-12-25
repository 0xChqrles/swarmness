//! `hx-eval` CLI: evaluator-side agent managing `$HX_EVAL`.
//!
//! Every subcommand prints exactly one JSON object to stdout and is safe to repeat (idempotent).

use clap::{Parser, Subcommand};
use hx_bench::eval_agent::{
    DeviceProbe, EvalAgent, EvalJobSpec, EvalPutPayload, FileDeviceProbe, PackDeviceProbe,
};
use std::io::{self, Read};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "hx-eval", about = "Evaluator-side agent for swarmness")]
struct Cli {
    /// Root directory for evaluator state (defaults to $HX_EVAL or ./hx-eval).
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    /// Logical evaluator identifier (never a hostname, 01-architecture.md §4.3; defaults to $HX_EVAL_ID or eval-1).
    #[arg(long, global = true)]
    evaluator_id: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Receive and verify a pinned artifact by hash (from --source dir or JSON bundle on stdin).
    Put {
        artifact_hash: String,
        #[arg(long)]
        source: Option<PathBuf>,
    },
    /// Register and start a job detached from the calling connection (reads job JSON from stdin).
    Start { job_id: String },
    /// Report the current state of a job.
    Status { job_id: String },
    /// Collect the raw trials and hash of a finished job.
    Collect { job_id: String },
    /// Delete a job's files once collected by the harness.
    Forget { job_id: String },
    /// Cancel our own job and release the lock.
    Cancel { job_id: String },
    /// Report whether the evaluator device is free, ours, or held by a foreign process.
    Device {
        #[arg(long)]
        pack_dir: Option<PathBuf>,
        #[arg(long, default_value = "./run")]
        run_cmd: String,
        #[arg(long)]
        device_file: Option<PathBuf>,
        #[arg(long)]
        foreign_pid_file: Option<PathBuf>,
    },
    /// Internal detached worker entrypoint invoked by `start`.
    #[command(name = "_run-job", hide = true)]
    RunJob { job_id: String },
}

fn main() {
    let cli = Cli::parse();
    let root = cli
        .root
        .or_else(|| std::env::var_os("HX_EVAL").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("hx-eval"));
    let evaluator_id = cli
        .evaluator_id
        .or_else(|| std::env::var("HX_EVAL_ID").ok())
        .unwrap_or_else(|| "eval-1".to_string());

    let exit_code = match run_cli(root, evaluator_id, cli.command) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(err) => {
            let payload = serde_json::json!({
                "v": 1,
                "ok": false,
                "error": err.to_string(),
            });
            println!("{payload}");
            1
        }
    };
    std::process::exit(exit_code);
}

fn run_cli(
    root: PathBuf,
    evaluator_id: String,
    command: Command,
) -> hx_bench::common::Result<serde_json::Value> {
    let mut agent = EvalAgent::new(root, evaluator_id)?;
    if let Ok(exe) = std::env::current_exe() {
        agent = agent.with_eval_binary(exe);
    }

    match command {
        Command::Put {
            artifact_hash,
            source,
        } => {
            let resp = if let Some(dir) = source {
                agent.put_from_dir(&artifact_hash, &dir)?
            } else {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                let payload: EvalPutPayload = serde_json::from_str(&buf)?;
                agent.put_from_payload(&artifact_hash, &payload)?
            };
            Ok(serde_json::to_value(resp)?)
        }
        Command::Start { job_id } => {
            hx_bench::common::validate_job_id(&job_id)?;
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            let spec: EvalJobSpec = serde_json::from_str(&buf)?;
            if spec.job_id != job_id {
                return Err(hx_bench::common::BenchError::InvalidJob(format!(
                    "job_id argument '{job_id}' does not match stdin spec '{}'",
                    spec.job_id
                )));
            }
            let resp = agent.start_detached(&spec)?;
            Ok(serde_json::to_value(resp)?)
        }
        Command::Status { job_id } => {
            hx_bench::common::validate_job_id(&job_id)?;
            let resp = agent.status(&job_id)?;
            Ok(serde_json::to_value(resp)?)
        }
        Command::Collect { job_id } => {
            hx_bench::common::validate_job_id(&job_id)?;
            let resp = agent.collect(&job_id)?;
            Ok(serde_json::to_value(resp)?)
        }
        Command::Forget { job_id } => {
            hx_bench::common::validate_job_id(&job_id)?;
            agent.forget(&job_id)
        }
        Command::Cancel { job_id } => {
            hx_bench::common::validate_job_id(&job_id)?;
            let resp = agent.cancel(&job_id)?;
            Ok(serde_json::to_value(resp)?)
        }
        Command::Device {
            pack_dir,
            run_cmd,
            device_file,
            foreign_pid_file,
        } => {
            let probe: Option<Box<dyn DeviceProbe>> =
                if device_file.is_some() || foreign_pid_file.is_some() {
                    Some(Box::new(FileDeviceProbe {
                        device_file: device_file
                            .unwrap_or_else(|| agent.root().join("nonexistent-device.json")),
                        foreign_pid_file,
                    }))
                } else {
                    pack_dir.map(|dir| {
                        Box::new(PackDeviceProbe {
                            pack_dir: dir,
                            run_cmd,
                            path_var: hx_bench::common::default_safe_path(),
                        }) as Box<dyn DeviceProbe>
                    })
                };
            let resp = agent.device(probe.as_deref())?;
            Ok(serde_json::to_value(resp)?)
        }
        Command::RunJob { job_id } => {
            hx_bench::common::validate_job_id(&job_id)?;
            let resp = agent.execute_job_sync(&job_id)?;
            Ok(serde_json::to_value(resp)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_subcommands() {
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "device"]).unwrap().command,
            Command::Device { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "put", "abcd"])
                .unwrap()
                .command,
            Command::Put { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "start", "j1"])
                .unwrap()
                .command,
            Command::Start { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "status", "j1"])
                .unwrap()
                .command,
            Command::Status { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "collect", "j1"])
                .unwrap()
                .command,
            Command::Collect { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "forget", "j1"])
                .unwrap()
                .command,
            Command::Forget { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx-eval", "cancel", "j1"])
                .unwrap()
                .command,
            Command::Cancel { .. }
        ));
    }
}
