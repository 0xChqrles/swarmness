use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "hx-eval", about = "Evaluator-side agent for swarmness")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Receive and verify a pinned artifact by hash.
    Put { artifact_hash: String },
    /// Register and start a job detached from the calling connection.
    Start { job_id: String },
    /// Report the current state of a job.
    Status { job_id: String },
    /// Collect the raw trials of a finished job.
    Collect { job_id: String },
    /// Delete a job's files once collected by the harness.
    Forget { job_id: String },
    /// Cancel our own job and release the lock.
    Cancel { job_id: String },
    /// Report whether the evaluator device is free, ours, or held by a foreign process.
    Device,
}

fn main() {
    let cli = Cli::parse();
    let payload = serde_json::json!({
        "status": "unimplemented",
        "command": format!("{:?}", cli.command),
        "version": hx_bench::crate_version(),
    });
    println!("{payload}");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_subcommand() {
        let cli = Cli::try_parse_from(["hx-eval", "device"]).expect("valid subcommand");
        assert!(matches!(cli.command, Command::Device));
    }
}
