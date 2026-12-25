//! `hx-heartbeat`: independent outside heartbeat watcher (M1-10, M1-T01u, 09-owner-controls.md §6.2).
//!
//! Runs completely outside the supervisor, reads `events.jsonl` strictly read-only, checks the
//! latest `heartbeat.sent` timestamp against configured fixed UTC hour(s) + grace window (default
//! 15 minutes), and emits exactly one `heartbeat_missed` push alert when the supervisor is dead.
//!
//! Exit codes:
//! - 0: heartbeat OK or within grace window
//! - 1: heartbeat missed (alert sent or already active)
//! - 2: invalid command line or configuration

use chrono::{DateTime, Utc};
use clap::Parser;
use hx_bench::alerts::{
    CommandAlertSink, FileAlertSink, HeartbeatCheckResult, HeartbeatWatcher,
    HeartbeatWatcherConfig, DEFAULT_HEARTBEAT_GRACE_MINUTES,
};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "hx-heartbeat",
    about = "Independent outside heartbeat watcher for swarmness"
)]
struct Cli {
    /// Path to the ledger events.jsonl (read-only; defaults to $HX_HOME/ledger/events.jsonl).
    #[arg(long)]
    events: Option<PathBuf>,

    /// Fixed UTC hour(s) (0..=23) when a supervisor heartbeat is expected (repeatable, default 8).
    #[arg(long = "hour")]
    hours: Vec<u32>,

    /// Grace window in minutes after each fixed hour before alerting (default 15).
    #[arg(long = "grace-minutes", default_value_t = DEFAULT_HEARTBEAT_GRACE_MINUTES)]
    grace_minutes: u32,

    /// File path to append sanitized push alert JSON lines (file sink).
    #[arg(long)]
    alert_file: Option<PathBuf>,

    /// External push/webhook executable that receives sanitized alert JSON on stdin.
    #[arg(long)]
    alert_cmd: Option<PathBuf>,

    /// Persistent watcher deduplication state file (never stored inside the ledger).
    #[arg(long)]
    state_file: Option<PathBuf>,

    /// Override current UTC time (RFC3339, for deterministic testing).
    #[arg(long)]
    now: Option<String>,

    /// Print structured JSON output.
    #[arg(long)]
    json: bool,
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { 2 } else { 0 };
            let _ = e.print();
            std::process::exit(code);
        }
    };

    let exit_code = run(cli);
    std::process::exit(exit_code);
}

fn run(cli: Cli) -> i32 {
    let events_path = cli
        .events
        .or_else(|| {
            std::env::var_os("HX_HOME")
                .map(|h| PathBuf::from(h).join("ledger").join("events.jsonl"))
        })
        .unwrap_or_else(|| PathBuf::from("ledger/events.jsonl"));

    let hours = if cli.hours.is_empty() {
        vec![8]
    } else {
        cli.hours
    };

    let now: DateTime<Utc> = match cli.now {
        Some(ref s) => match DateTime::parse_from_rfc3339(s) {
            Ok(dt) => dt.with_timezone(&Utc),
            Err(e) => {
                eprintln!("error: invalid --now RFC3339 timestamp '{s}': {e}");
                return 2;
            }
        },
        None => Utc::now(),
    };

    let config = HeartbeatWatcherConfig {
        fixed_hours_utc: hours,
        grace_minutes: cli.grace_minutes,
    };

    let mut watcher = match HeartbeatWatcher::new(config, cli.state_file) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };

    let result = if let Some(cmd) = cli.alert_cmd {
        let sink = CommandAlertSink::new(cmd, Vec::new());
        watcher.check_at(now, &events_path, &sink)
    } else {
        let alert_file = cli
            .alert_file
            .unwrap_or_else(|| PathBuf::from("hx-heartbeat-alerts.jsonl"));
        let sink = FileAlertSink::new(alert_file);
        watcher.check_at(now, &events_path, &sink)
    };

    match result {
        Ok(res) => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_string())
                );
            } else {
                match &res {
                    HeartbeatCheckResult::Ok {
                        scheduled,
                        last_heartbeat,
                    } => println!(
                        "ok: heartbeat observed at {last_heartbeat} for window {scheduled}"
                    ),
                    HeartbeatCheckResult::WithinGrace {
                        scheduled,
                        deadline,
                    } => println!("within_grace: waiting until {deadline} for window {scheduled}"),
                    HeartbeatCheckResult::MissedAlertSent {
                        scheduled,
                        delivered,
                        ..
                    } => println!(
                        "heartbeat_missed: window {scheduled} missed; alert delivered={delivered}"
                    ),
                    HeartbeatCheckResult::AlreadyAlerted { scheduled, .. } => println!(
                        "heartbeat_missed: window {scheduled} still missed (alert already sent)"
                    ),
                }
            }
            match res {
                HeartbeatCheckResult::Ok { .. } | HeartbeatCheckResult::WithinGrace { .. } => 0,
                HeartbeatCheckResult::MissedAlertSent { .. }
                | HeartbeatCheckResult::AlreadyAlerted { .. } => 1,
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_heartbeat_cli() {
        let cli = Cli::try_parse_from([
            "hx-heartbeat",
            "--events",
            "events.jsonl",
            "--hour",
            "8",
            "--hour",
            "20",
            "--grace-minutes",
            "15",
            "--alert-file",
            "alerts.jsonl",
            "--state-file",
            "state.json",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.hours, vec![8, 20]);
        assert_eq!(cli.grace_minutes, 15);
        assert!(cli.json);
    }
}
