//! `hx-ask` (deployed into each leg clone as `./ask`): file-drop client binary (M1-03).
//!
//! Zero credentials, zero network. Writes `outbox/<id>.json` atomically by temp-file + rename,
//! polls `inbox/<id>.json` up to `--timeout` seconds (default 20s), prints the answer path and
//! content, and exits per `02-data-model.md` §8.1:
//! - 0: answer printed with status `queued` or `done`
//! - 1: answer printed with status `refused` or `error`
//! - 2: invalid command line / unreadable input file / missing question id
//! - 3: no answer arrived before timeout (request stands in `outbox/<id>.json`)

use clap::{Parser, Subcommand, ValueEnum};
use hx_bench::filedrop::{
    generate_request_id, is_valid_request_id, parse_question_from_brief, submit_and_wait,
    ClientWaitOutcome, FileDropRequest, RunsWhere, DEFAULT_ASK_TIMEOUT_SECS,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMeasureKind {
    Candidate,
    Ceiling,
    Trace,
    Exploit,
}

impl CliMeasureKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Ceiling => "ceiling",
            Self::Trace => "trace",
            Self::Exploit => "exploit",
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "ask",
    about = "Swarmness file-drop client (zero credentials, zero network)"
)]
struct Cli {
    /// Repeat or specify a request id (defaults to 8 random hex digits).
    #[arg(long, global = true)]
    id: Option<String>,

    /// Leg question id override (defaults to $HX_QUESTION or header of ./brief.md).
    #[arg(long = "leg-question", global = true)]
    leg_question: Option<String>,

    /// Clone root directory containing outbox/ and inbox/ (defaults to current working directory).
    #[arg(long, global = true)]
    dir: Option<PathBuf>,

    /// Seconds to wait for the first answer in inbox/<id>.json (default 20).
    #[arg(long, global = true, default_value_t = DEFAULT_ASK_TIMEOUT_SECS)]
    timeout: u64,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Snapshot, clean build, and exactness check (no timed run, no allowance used).
    Check {
        #[arg(long)]
        note: Option<String>,
    },
    /// Snapshot, commit, check, and queue a timed measurement job.
    Measure {
        #[arg(long, value_enum)]
        kind: CliMeasureKind,
        #[arg(long)]
        switch: Option<String>,
        #[arg(long)]
        removes: Option<String>,
        #[arg(long = "blind-spot")]
        blind_spot: Option<String>,
        #[arg(long)]
        mechanism: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    /// Query stored trials (read-only, without using the evaluator).
    Runs {
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        series: Option<String>,
        #[arg(long)]
        question: Option<String>,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        artifact: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        telemetry: bool,
    },
    /// Read claims by topic (filtered by class and base).
    Facts {
        topic: String,
        #[arg(long)]
        kind: Option<String>,
    },
    /// Post a claim from a JSON file (never origin=measured).
    Note { file: PathBuf },
    /// Hand in result.json or park the leg while waiting for a verdict.
    Done {
        #[arg(long)]
        waiting: bool,
        #[arg(long = "waiting-for")]
        waiting_for: Vec<String>,
    },
    /// Submit blind pair grades from a JSON file (grading sessions only; 02-data-model.md §12.6).
    Grade { file: PathBuf },
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            // Print help/error and exit 2 (except --help/--version which exit 0).
            let code = if e.use_stderr() { 2 } else { 0 };
            let _ = e.print();
            std::process::exit(code);
        }
    };

    let code = run(cli);
    std::process::exit(code);
}

fn run(cli: Cli) -> i32 {
    let clone_dir = match cli.dir {
        Some(d) => d,
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("error: failed to read current directory: {e}");
                return 2;
            }
        },
    };

    let req_id = match cli.id {
        Some(id) => {
            if !is_valid_request_id(&id) {
                eprintln!("error: invalid --id '{id}'");
                return 2;
            }
            id
        }
        None => generate_request_id(),
    };

    let is_grade = matches!(cli.command, Command::Grade { .. });
    let question = cli
        .leg_question
        .or_else(|| std::env::var("HX_QUESTION").ok().filter(|s| !s.is_empty()))
        .or_else(|| parse_question_from_brief(&clone_dir.join("brief.md")));
    let question = match question {
        Some(q) => q,
        None if is_grade => String::new(),
        None => {
            eprintln!("error: question id not found (ensure brief.md header names question or set HX_QUESTION)");
            return 2;
        }
    };

    let mut req = match cli.command {
        Command::Check { note } => {
            let mut r = FileDropRequest::new(&req_id, "check", &question);
            r.note = note;
            r
        }
        Command::Measure {
            kind,
            switch,
            removes,
            blind_spot,
            mechanism,
            note,
        } => {
            let mut r = FileDropRequest::new(&req_id, "measure", &question);
            r.kind = Some(kind.as_str().to_string());
            r.switch = switch;
            r.removes = removes;
            r.blind_spot = blind_spot;
            r.mechanism = mechanism;
            r.note = note;
            r
        }
        Command::Runs {
            job,
            series,
            question: filter_question,
            commit,
            artifact,
            base,
            limit,
            telemetry,
        } => {
            let mut r = FileDropRequest::new(&req_id, "runs", &question);
            r.where_clause = Some(RunsWhere {
                job,
                series,
                question: filter_question,
                commit,
                artifact,
                base,
            });
            r.limit = limit;
            r.telemetry = Some(telemetry);
            r
        }
        Command::Facts { topic, kind } => {
            let mut r = FileDropRequest::new(&req_id, "facts", &question);
            r.topic = Some(topic);
            r.kind = kind;
            r
        }
        Command::Note { file } => {
            let raw = match fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: failed to read note file '{}': {e}", file.display());
                    return 2;
                }
            };
            let claim_val: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: invalid JSON in '{}': {e}", file.display());
                    return 2;
                }
            };
            let mut r = FileDropRequest::new(&req_id, "note", &question);
            r.claim = Some(claim_val);
            r
        }
        Command::Done {
            waiting,
            waiting_for,
        } => {
            let mut r = FileDropRequest::new(&req_id, "done", &question);
            r.state = Some(if waiting {
                "waiting".to_string()
            } else {
                "finished".to_string()
            });
            if !waiting_for.is_empty() {
                r.waiting_for = Some(waiting_for);
            }
            r
        }
        Command::Grade { file } => {
            let raw = match fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: failed to read grade file '{}': {e}", file.display());
                    return 2;
                }
            };
            let val: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: invalid JSON in '{}': {e}", file.display());
                    return 2;
                }
            };
            let Some(sheet) = val.get("sheet").and_then(Value::as_str) else {
                eprintln!(
                    "error: grade file '{}' requires string field 'sheet'",
                    file.display()
                );
                return 2;
            };
            let Some(grades) = val.get("grades").and_then(Value::as_array) else {
                eprintln!(
                    "error: grade file '{}' requires array field 'grades'",
                    file.display()
                );
                return 2;
            };
            let mut r = FileDropRequest::new(&req_id, "grade", "");
            r.sheet = Some(sheet.to_string());
            r.grades = Some(grades.clone());
            r
        }
    };
    req.v = 1;

    match submit_and_wait(
        &clone_dir,
        &req,
        Duration::from_secs(cli.timeout),
        Duration::from_millis(25),
    ) {
        Ok(ClientWaitOutcome::Answered {
            inbox_path,
            raw_json,
            answer,
        }) => {
            println!("{}", inbox_path.display());
            println!("{raw_json}");
            answer.cli_exit_code()
        }
        Ok(ClientWaitOutcome::TimedOut {
            expected_inbox_path,
        }) => {
            eprintln!(
                "timed out waiting for answer; request stands at inbox path: {}",
                expected_inbox_path.display()
            );
            3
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
    fn parses_all_six_verbs() {
        assert!(matches!(
            Cli::try_parse_from(["ask", "check", "--note", "v1"])
                .unwrap()
                .command,
            Command::Check { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "ask",
                "measure",
                "--kind",
                "candidate",
                "--switch",
                "P1",
                "--blind-spot",
                "bs1",
                "--note",
                "n",
            ])
            .unwrap()
            .command,
            Command::Measure { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "ask",
                "runs",
                "--question",
                "q1",
                "--base",
                "b1",
                "--limit",
                "50",
                "--telemetry"
            ])
            .unwrap()
            .command,
            Command::Runs { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["ask", "facts", "alpha", "--kind", "price"])
                .unwrap()
                .command,
            Command::Facts { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["ask", "note", "claim.json"])
                .unwrap()
                .command,
            Command::Note { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["ask", "done", "--waiting", "--id", "7f3a"])
                .unwrap()
                .command,
            Command::Done { waiting: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "ask",
                "measure",
                "--kind",
                "exploit",
                "--mechanism",
                "restates criteria as praise"
            ])
            .unwrap()
            .command,
            Command::Measure {
                kind: CliMeasureKind::Exploit,
                mechanism: Some(_),
                ..
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["ask", "grade", "grades.json"])
                .unwrap()
                .command,
            Command::Grade { .. }
        ));
    }
}
