//! `hx` CLI binary (`docs/spec/09-owner-controls.md`, M0 + M1).
//!
//! Exit codes:
//! - 0: success / all tests passed / no blocking doctor item is `no` or `unknown`
//! - 1: refused / failed / `not run` (in `hx test`) / blocking doctor item failed or unknown
//! - 2: wrong command line arguments
//! - 3: no answer from supervisor in time (or second supervisor instance)

mod m0_tests;
mod m1_tests;
mod m2_tests;
mod m3_tests;
mod m4_tests;

use chrono::{DateTime, Duration, Utc};
use clap::{Parser, Subcommand};
use hx_bench::bench::{BenchService, MeasureRequest, MeasureSeriesResult};
use hx_bench::common::{BenchError, BuildUse};
use hx_bench::doctor::{
    format_doctor_report, load_attest_store_from_ledger, record_attest_to_ledger,
    record_doctor_report_to_ledger, run_doctor, AttestSubject, DoctorConfig, Provider,
};
use hx_bench::eval_agent::EvalAgent;
use hx_bench::morning::{
    build_morning_view, format_duration_short, format_status_one_screen, parse_duration_str,
    read_status_view, write_morning_view_file,
};
use hx_bench::supervisor::{send_owner_command, OwnerCommand, SupervisorLock};
use hx_core::{import_notes, run_pack_conformance, CheckStatus, Ledger, PrivacyClass};
use hx_release::approval::{
    approve_tree, current_standing_rule, load_release_approval, revoke_approval, set_standing_rule,
    ApprovalCondition,
};
use hx_release::controller::{load_release, ReleaseRecord};
use hx_release::export::ExportReport;
use hx_release::rule::decide_d39;
use m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestStatus};
use m1_tests::{find_sibling_binary, run_m1_suite, M1RunOptions};
use m2_tests::{run_m2_suite, M2RunOptions};
use m3_tests::{run_m3_suite, M3RunOptions};
use m4_tests::{run_m4_suite, M4RunOptions};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::Duration as StdDuration;
use thiserror::Error;

#[derive(Debug, Error)]
enum CliError {
    #[error("{0}")]
    BadArgs(String),
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    SupervisorTimeout(String),
}

impl CliError {
    fn exit_code(&self) -> i32 {
        match self {
            Self::BadArgs(_) => 2,
            Self::Failed(_) => 1,
            Self::SupervisorTimeout(_) => 3,
        }
    }
}

fn map_control_err(err: BenchError) -> CliError {
    match err {
        BenchError::EvaluatorUnavailable(msg) => CliError::SupervisorTimeout(msg),
        BenchError::SupervisorAlreadyRunning => {
            CliError::SupervisorTimeout("another supervisor holds supervisor.lockfile".to_string())
        }
        other => CliError::Failed(other.to_string()),
    }
}

#[derive(Debug, Parser)]
#[command(name = "hx", about = "Swarmness harness CLI")]
struct Cli {
    /// Harness home directory (default: $HX_HOME or ./.hx).
    #[arg(long, global = true)]
    home: Option<PathBuf>,

    /// Pack directory (default: $HX_PACK, $HX_HOME/pack, or ./packs/toy).
    #[arg(long, global = true)]
    pack: Option<PathBuf>,

    /// Evaluator root directory (default: $HX_EVAL or $HX_HOME/eval).
    #[arg(long, global = true)]
    eval: Option<PathBuf>,

    /// Source git repository directory (default: $HX_REPO, $HX_HOME/source.git, or .).
    #[arg(long, global = true)]
    repo: Option<PathBuf>,

    /// Logical evaluator identifier (default: $HX_EVAL_ID or eval-1).
    #[arg(long, global = true)]
    evaluator_id: Option<String>,

    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: SubCommand,
}

#[derive(Debug, Subcommand)]
enum SubCommand {
    /// Submit a commit for clean build, exactness check, and measurement.
    Measure {
        /// Git commit hash (or ref) to measure.
        commit: String,
        /// Measurement kind: candidate, ceiling, or trace.
        #[arg(long, default_value = "candidate")]
        kind: String,
        /// Switch name if candidate sits behind a switch.
        #[arg(long)]
        switch: Option<String>,
        /// Resource removed (required when --kind ceiling).
        #[arg(long)]
        removes: Option<String>,
        /// Blind spot id from pack's [[blind_spot]] list.
        #[arg(long = "blind-spot")]
        blind_spot: Option<String>,
        /// Explicit base commit hash (defaults to latest recorded base or commit's parent).
        #[arg(long)]
        base: Option<String>,
        /// Run jobs to verdict/price/trace and print each look as it arrives.
        #[arg(long)]
        wait: bool,
    },

    /// Compute the chance that a tree passes the live official bar.
    Chance {
        /// Tree hash, commit hash, or artifact hash.
        tree: String,
        /// Lineage name (defaults to latest base lineage or "main").
        #[arg(long)]
        lineage: Option<String>,
        /// Override predicted official mean `m`.
        #[arg(long = "predicted-mean")]
        predicted_mean: Option<f64>,
        /// Official single-run spread `s_official` (default: 0.55).
        #[arg(long = "s-official", default_value_t = 0.55)]
        s_official: f64,
        /// Local measurement standard error `s_local` (default: 0.125).
        #[arg(long = "s-local", default_value_t = 0.125)]
        s_local: f64,
        /// Bad-draw share `b` (default: 0.1).
        #[arg(long = "bad-draw", default_value_t = 0.1)]
        bad_draw: f64,
        /// Number of exclusive official runs (default: 1).
        #[arg(long = "exclusive-runs", default_value_t = 1)]
        exclusive_runs: usize,
        /// Optional queued-work later chance `P_later` for D39 recommendation (defaults to `P_now`).
        #[arg(long = "p-later")]
        p_later: Option<f64>,
        /// Optional hourly field pass hazard `h` in [0, 1] for D39 recommendation (default: 0.0).
        #[arg(long = "hazard", default_value_t = 0.0)]
        hazard: f64,
        /// Optional hours of queued work for D39 recommendation (default: 0.0).
        #[arg(long = "hours", default_value_t = 0.0)]
        hours: f64,
    },

    /// Run offline tool, environment, and attestation checks (D-01..D-18; zero model calls).
    Doctor {
        /// Filter to a single vendor tool: claude, codex, or agy.
        #[arg(long)]
        tool: Option<String>,
        /// Filter to a single doctor item id (e.g. D-18).
        #[arg(long)]
        item: Option<String>,
        /// Disable PATH lookup (treat all vendor tool binaries as missing).
        #[arg(long = "no-path-search")]
        no_path_search: bool,
    },

    /// Record an owner attestation or list recorded attestations with their age.
    Attest {
        /// Positional args: either none (list) or <provider> <subject> <value>.
        args: Vec<String>,
        /// Optional note (must never contain emails or credentials).
        #[arg(long)]
        note: Option<String>,
    },

    /// Read-only one-screen status from the ledger alone (works with supervisor down).
    Status {
        /// Generate and print the private Markdown morning view with record IDs.
        #[arg(long)]
        morning: bool,
    },

    /// Set, clear, or inspect the owner lease allowing legs to start.
    Lease {
        /// Duration (e.g. 24h, 12h, 30m) or `off`; omit to print remaining time.
        duration: Option<String>,
    },

    /// Stop dispatching new legs (globally or for one provider); running legs continue.
    Pause {
        /// Optional provider to pause: claude, codex, or agy.
        #[arg(long)]
        provider: Option<String>,
    },

    /// Resume dispatching legs (clears pause, drain, and STOP file unless --provider is given).
    Resume {
        /// Optional provider to resume: claude, codex, or agy.
        #[arg(long)]
        provider: Option<String>,
    },

    /// Stop dispatching new legs and finish current running legs and queued jobs.
    Drain,

    /// Write STOP file and end all running leg process groups cleanly within 30 seconds.
    Stop,

    /// File a new owner question (passes duplicate and closure admission checks).
    Ask {
        /// Question kind: account, build, lift, or combine.
        #[arg(long)]
        kind: String,
        /// Optional pool or subsystem name.
        #[arg(long)]
        pool: Option<String>,
        /// Optional numeric target.
        #[arg(long)]
        target: Option<f64>,
        /// Confidentiality class: open or private (default: private).
        #[arg(long, default_value = "private")]
        class: String,
        /// Question statement text.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },

    /// Pin a question ahead of the ranking (or unpin with --off).
    Pin {
        /// Question id (e.g. q1).
        question: String,
        /// Return the question to normal ranking.
        #[arg(long)]
        off: bool,
    },

    /// Close a question as dropped by the owner (writes NO closure claim).
    Drop {
        /// Question id (e.g. q1).
        question: String,
        /// Reason for dropping.
        #[arg(long)]
        reason: String,
    },

    /// Reopen a closed/blocked question or file a build question reopening a closure claim.
    Reopen {
        /// Question id or closure claim id.
        target: String,
        /// Reason for reopening.
        #[arg(long)]
        reason: String,
    },

    /// Import historical notes into `read` claims (never `measured`).
    Import {
        /// Path to historical notes file (JSONL, TOML, or structured Markdown).
        notes_file: PathBuf,
        /// Validate and report counts without modifying the ledger.
        #[arg(long = "dry-run")]
        dry_run: bool,
    },

    /// Change the privacy class of one record (owner only; lowering requires --reason).
    Class {
        /// Record id (e.g. q1, c2, p3, b1).
        record: String,
        /// Target privacy class: open, private, or sealed.
        class: String,
        /// Owning family when setting class to `sealed` (claude, gpt, or gemini).
        #[arg(long = "to-family")]
        to_family: Option<String>,
        /// Reason for lowering the record's class (required when lowering).
        #[arg(long)]
        reason: Option<String>,
    },

    /// Approve one staged tree hash for release, revoke an approval, configure the
    /// standing rule, or list staged releases and approvals (D40, M3-04).
    Approve {
        /// Exact tree hash to approve (omit to list staged releases & approvals).
        tree_hash: Option<String>,
        /// Required RFC3339 expiry timestamp for approval or `--standing on`.
        #[arg(long)]
        expires: Option<String>,
        /// Optional live condition (v1: `"chance >= <number>"`).
        #[arg(long = "if")]
        condition: Option<String>,
        /// Withdraw an existing approval for `<tree-hash>` before sending.
        #[arg(long)]
        revoke: Option<String>,
        /// Configure the optional standing approval rule (`on` or `off`; OFF by default).
        #[arg(long)]
        standing: Option<String>,
        /// Optional explicit release ID when multiple staged releases exist for the same tree.
        #[arg(long)]
        release: Option<String>,
        /// Optional reason when revoking an approval.
        #[arg(long)]
        reason: Option<String>,
    },

    /// Run pack conformance checks or milestone acceptance tests.
    Test {
        #[command(subcommand)]
        target: TestCommand,
    },
}

#[derive(Debug, Subcommand)]
enum TestCommand {
    /// Run the 9 pack conformance checks on <directory>.
    Pack {
        /// Path to the pack directory.
        directory: PathBuf,
    },
    /// Run M0 acceptance tests (M0-T01..M0-T11) in isolated temporary ledgers.
    M0 {
        /// Optional single test id (e.g. M0-T03).
        test_id: Option<String>,
        /// Path to real pack for real-card tests (M0-T01, M0-T04, M0-T11).
        #[arg(long = "real-pack")]
        real_pack: Option<PathBuf>,
        /// Path to fixtures directory for M0-T10 backtest.
        #[arg(long)]
        fixtures: Option<PathBuf>,
        /// Explicit path to toy pack directory (defaults to ./packs/toy).
        #[arg(long = "toy-pack")]
        toy_pack: Option<PathBuf>,
    },
    /// Run M1 acceptance tests (M1-T01a..u, M1-T02a/b, M1-T03a/b/c, M1-T04a/b, M1-T05).
    M1 {
        /// Optional test id or prefix (e.g. M1-T01, M1-T01a, M1-T02, M1-T03, M1-T04, M1-T05).
        test_id: Option<String>,
        /// Path to a recorded >=12h real night ledger directory for M1-T05.
        #[arg(long = "night-ledger")]
        night_ledger: Option<PathBuf>,
        /// Explicit path to toy pack directory (defaults to ./packs/toy).
        #[arg(long = "toy-pack")]
        toy_pack: Option<PathBuf>,
    },
    /// Run M2 acceptance tests (M2-T01..M2-T07, plus M0 toy and M1 offline tests when running all).
    M2 {
        /// Optional test id or prefix (e.g. M2-T01 .. M2-T07).
        test_id: Option<String>,
        /// Path to a recorded >=48h real-plan soak ledger directory for real-plan sign-off on M2-T07.
        #[arg(long = "real-soak")]
        real_soak: Option<PathBuf>,
        /// Explicit path to toy pack directory (defaults to ./packs/toy).
        #[arg(long = "toy-pack")]
        toy_pack: Option<PathBuf>,
    },
    /// Run M3 acceptance tests (M3-T01..M3-T04, plus M0-M2 offline tests when running all).
    M3 {
        /// Optional test id or prefix (e.g. M3-T01 .. M3-T04).
        test_id: Option<String>,
        /// Optional private recorded-history fixtures directory for M3-T02.
        #[arg(long = "real-fixtures")]
        real_fixtures: Option<PathBuf>,
        /// Explicit path to toy pack directory (defaults to ./packs/toy).
        #[arg(long = "toy-pack")]
        toy_pack: Option<PathBuf>,
    },
    /// Run M4 acceptance tests (M4-T01 and M4-T02).
    M4 {
        /// Optional test id or prefix (`M4-T01` or `M4-T02`).
        test_id: Option<String>,
        /// Explicit path to the second deterministic pack (defaults to ./packs/sim).
        #[arg(long = "sim-pack")]
        sim_pack: Option<PathBuf>,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = match dispatch(cli) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            err.exit_code()
        }
    };
    std::process::exit(code);
}

fn resolve_home(cli: &Cli) -> PathBuf {
    cli.home
        .clone()
        .or_else(|| std::env::var_os("HX_HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(".hx"))
}

fn resolve_eval(cli: &Cli, home: &Path) -> PathBuf {
    cli.eval
        .clone()
        .or_else(|| std::env::var_os("HX_EVAL").map(PathBuf::from))
        .unwrap_or_else(|| home.join("eval"))
}

fn resolve_evaluator_id(cli: &Cli) -> String {
    cli.evaluator_id
        .clone()
        .or_else(|| std::env::var("HX_EVAL_ID").ok())
        .unwrap_or_else(|| "eval-1".to_string())
}

fn resolve_pack(cli: &Cli, home: &Path) -> Result<PathBuf, CliError> {
    if let Some(ref p) = cli.pack {
        return Ok(p.clone());
    }
    if let Some(p) = std::env::var_os("HX_PACK") {
        return Ok(PathBuf::from(p));
    }
    let home_pack = home.join("pack");
    if home_pack.join("pack.toml").is_file() {
        return Ok(home_pack);
    }
    let local_toy = PathBuf::from("packs/toy");
    if local_toy.join("pack.toml").is_file() {
        return Ok(local_toy);
    }
    let manifest_toy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy");
    if manifest_toy.join("pack.toml").is_file() {
        return Ok(manifest_toy);
    }
    Err(CliError::Failed(
        "could not locate pack directory (pass --pack <dir> or set HX_PACK)".to_string(),
    ))
}

fn resolve_repo(cli: &Cli, home: &Path) -> PathBuf {
    if let Some(ref r) = cli.repo {
        return r.clone();
    }
    if let Some(r) = std::env::var_os("HX_REPO") {
        return PathBuf::from(r);
    }
    let home_repo = home.join("source.git");
    if home_repo.exists() {
        return home_repo;
    }
    PathBuf::from(".")
}

fn resolve_git_rev(repo: &Path, rev: &str) -> Result<String, CliError> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
        .output()
        .map_err(|e| CliError::Failed(format!("failed to invoke git: {e}")))?;
    if !out.status.success() {
        return Err(CliError::Failed(format!(
            "cannot resolve commit '{rev}' in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn dispatch(cli: Cli) -> Result<i32, CliError> {
    let json_mode = cli.json;
    let home = resolve_home(&cli);
    let eval_root = resolve_eval(&cli, &home);
    let evaluator_id = resolve_evaluator_id(&cli);

    match cli.command {
        SubCommand::Measure {
            ref commit,
            ref kind,
            ref switch,
            ref removes,
            ref blind_spot,
            ref base,
            wait,
        } => {
            let use_kind = match kind.as_str() {
                "candidate" => BuildUse::Candidate,
                "ceiling" => {
                    if removes.as_deref().is_none_or(|s| s.trim().is_empty()) {
                        return Err(CliError::BadArgs(
                            "--kind ceiling requires --removes <RESOURCE>".to_string(),
                        ));
                    }
                    BuildUse::Ceiling
                }
                "trace" => BuildUse::Trace,
                other => {
                    return Err(CliError::BadArgs(format!(
                        "invalid --kind '{other}': expected candidate, ceiling, or trace"
                    )));
                }
            };

            let pack_dir = resolve_pack(&cli, &home)?;
            let repo_dir = resolve_repo(&cli, &home);
            let resolved_commit = resolve_git_rev(&repo_dir, commit)?;

            let mut eval_agent = EvalAgent::new(&eval_root, &evaluator_id)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if let Some(bin) = find_hx_eval_binary() {
                eval_agent = eval_agent.with_eval_binary(bin);
            }

            let mut bench = BenchService::open(&home, &pack_dir, &repo_dir)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            // Resolve base commit & artifact: explicit --base, else ledger's latest base, else parent commit.
            let (base_commit, base_artifact, base_expected_path) = if let Some(ref b) = base {
                let b_sha = resolve_git_rev(&repo_dir, b)?;
                let rec = bench
                    .prepare_base(&b_sha, &eval_agent)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                (b_sha, rec.hash, rec.expected_path)
            } else if let Some((_bid, b_commit, b_art, _lin)) = bench
                .ledger()
                .latest_base()
                .map_err(|e| CliError::Failed(e.to_string()))?
            {
                let exp = bench
                    .state()
                    .artifacts
                    .get(&b_art)
                    .and_then(|a| a.expected_path.clone())
                    .or_else(|| Some("base".to_string()));
                (b_commit, b_art, exp)
            } else {
                let parent_sha = resolve_git_rev(&repo_dir, &format!("{resolved_commit}~1"))
                    .unwrap_or_else(|_| resolved_commit.clone());
                let rec = bench
                    .prepare_base(&parent_sha, &eval_agent)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                (parent_sha, rec.hash, rec.expected_path)
            };

            let priority = match use_kind {
                BuildUse::Ceiling | BuildUse::Trace => 4,
                _ => 5,
            };
            let req = MeasureRequest {
                commit_hash: resolved_commit.clone(),
                base_commit,
                base_artifact,
                base_expected_path,
                use_kind,
                priority,
                evaluator_id,
                switch: switch.clone(),
                force_check: false,
                removes: removes.clone(),
                blind_spot: blind_spot.clone(),
                trace_counter: if use_kind == BuildUse::Trace {
                    bench.pack().counters.standing.first().cloned()
                } else {
                    None
                },
                question: None,
                leg: None,
                device_file: None,
                foreign_pid_file: None,
                poll_interval_ms: 25,
            };

            if wait {
                let result = bench
                    .measure_to_verdict(req, &eval_agent)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&result)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    match &result {
                        MeasureSeriesResult::Refused {
                            job_id,
                            reason,
                            detail,
                            ..
                        } => {
                            println!(
                                "refused job={job_id} reason={} detail={detail}",
                                reason.as_str()
                            );
                        }
                        MeasureSeriesResult::Candidate {
                            series_id,
                            looks,
                            final_verdict,
                            ..
                        } => {
                            for look in looks {
                                let prov = if look.verdict.spread_provisional {
                                    " spread provisional"
                                } else {
                                    ""
                                };
                                println!(
                                    "series={series_id} verdict={} outcome={} mean={:+.4} se={:.4} jobs={}{prov}",
                                    look.id,
                                    look.verdict.outcome,
                                    look.verdict.mean.unwrap_or(0.0),
                                    look.verdict.se.unwrap_or(0.0),
                                    look.verdict.jobs.len()
                                );
                            }
                            if final_verdict.verdict.spread_provisional {
                                println!("spread provisional");
                            }
                        }
                        MeasureSeriesResult::Ceiling {
                            series_id,
                            claim_id,
                            mean,
                            se,
                            jobs,
                            spread_provisional,
                            ..
                        } => {
                            let prov = if *spread_provisional {
                                " spread provisional"
                            } else {
                                ""
                            };
                            println!(
                                "series={series_id} outcome=priced claim={claim_id} mean={mean:+.4} se={se:.4} jobs={}{prov}",
                                jobs.len()
                            );
                        }
                        MeasureSeriesResult::Trace {
                            series_id,
                            job_id,
                            trial_count,
                            ..
                        } => {
                            println!(
                                "series={series_id} job={job_id} outcome=traced trials={trial_count}"
                            );
                        }
                        MeasureSeriesResult::Voided { series_id, reason } => {
                            println!("series={series_id} outcome=void reason={reason}");
                        }
                    }
                }
                let ok = !matches!(
                    result,
                    MeasureSeriesResult::Refused { .. } | MeasureSeriesResult::Voided { .. }
                );
                Ok(if ok { 0 } else { 1 })
            } else {
                let job = bench
                    .submit_measure(req)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                if job.state == hx_bench::common::JobState::Refused {
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&job)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!(
                            "refused job={} reason={} detail={}",
                            job.id,
                            job.refusal.map(|r| r.as_str()).unwrap_or("refused"),
                            job.detail.as_deref().unwrap_or("")
                        );
                    }
                    return Ok(1);
                }
                let checked = bench
                    .build_and_check_job(&job.id, &eval_agent)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&checked)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else if checked.state == hx_bench::common::JobState::Refused {
                    println!(
                        "refused job={} reason={} detail={}",
                        checked.id,
                        checked.refusal.map(|r| r.as_str()).unwrap_or("refused"),
                        checked.detail.as_deref().unwrap_or("")
                    );
                } else {
                    println!(
                        "queued job={} series={} commit={} state={}",
                        checked.id,
                        checked.series,
                        checked.commit_hash,
                        checked.state.as_str()
                    );
                }
                Ok(if checked.state == hx_bench::common::JobState::Refused {
                    1
                } else {
                    0
                })
            }
        }

        SubCommand::Chance {
            ref tree,
            ref lineage,
            predicted_mean,
            s_official,
            s_local,
            bad_draw,
            exclusive_runs,
            p_later,
            hazard,
            hours,
        } => {
            if !hazard.is_finite() || !(0.0..=1.0).contains(&hazard) {
                return Err(CliError::BadArgs(
                    "--hazard must be finite and within [0.0, 1.0]".to_string(),
                ));
            }
            if !hours.is_finite() || hours < 0.0 {
                return Err(CliError::BadArgs(
                    "--hours must be finite and >= 0.0".to_string(),
                ));
            }
            if let Some(pl) = p_later {
                if !pl.is_finite() || !(0.0..=1.0).contains(&pl) {
                    return Err(CliError::BadArgs(
                        "--p-later must be finite and within [0.0, 1.0]".to_string(),
                    ));
                }
            }

            let pack_dir = resolve_pack(&cli, &home)?;
            let repo_dir = resolve_repo(&cli, &home);
            let mut bench = BenchService::open(&home, &pack_dir, &repo_dir)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            let lin = match lineage {
                Some(l) => l.clone(),
                None => bench
                    .ledger()
                    .latest_base()
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .map(|b| b.3)
                    .unwrap_or_else(|| "main".to_string()),
            };

            let pred_m = match predicted_mean {
                Some(m) => m,
                None => bench
                    .ledger()
                    .latest_calibration(&lin, &evaluator_id)
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .map(|c| c.official_mean)
                    .unwrap_or(1500.0),
            };

            let outcome = bench
                .evaluate_chance(
                    tree,
                    &lin,
                    &evaluator_id,
                    pred_m,
                    s_official,
                    s_local,
                    bad_draw,
                    exclusive_runs,
                )
                .map_err(|e| CliError::Failed(e.to_string()))?;

            match outcome {
                Ok(report) => {
                    let c = &report.chance;
                    let eff_p_later = p_later.unwrap_or(c.chance);
                    let wait_value = eff_p_later * (1.0 - hazard).powf(hours);
                    let (rec, rec_reason) = decide_d39(c.chance, eff_p_later, hazard, hours);

                    if json_mode {
                        let mut val = serde_json::to_value(&report)
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert(
                                "recommendation".to_string(),
                                serde_json::json!(rec.as_str()),
                            );
                            obj.insert(
                                "recommendation_reason".to_string(),
                                serde_json::json!(rec_reason),
                            );
                            obj.insert("p_later".to_string(), serde_json::json!(eff_p_later));
                            obj.insert("h".to_string(), serde_json::json!(hazard));
                            obj.insert("hours".to_string(), serde_json::json!(hours));
                            obj.insert("wait_value".to_string(), serde_json::json!(wait_value));
                        }
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&val)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!("tree: {}", report.tree_id);
                        println!(
                            "lineage: {} (evaluator: {}, offset: {:+.4})",
                            report.lineage, report.evaluator_id, report.offset
                        );
                        println!("m: {:.4}", c.m);
                        println!(
                            "bar: {:.4}  step: {:.4}  pass_mark: {:.4}",
                            c.bar, c.step, c.pass_mark
                        );
                        println!("margin: {:+.4}", c.margin);
                        println!(
                            "s_official: {:.4}  s_offset: {:.4}  s_local: {:.4}  b: {:.4}",
                            c.s_official, c.s_offset, c.s_local, c.b
                        );
                        println!(
                            "chance_one_run: {:.4} ({:.1}%)",
                            c.chance_one_run,
                            c.chance_one_run * 100.0
                        );
                        println!(
                            "P_now (k={}): {:.4} ({:.1}%)",
                            c.exclusive_runs,
                            c.chance,
                            c.chance * 100.0
                        );
                        if let Some(m80) = c.margin_for_80_pct {
                            println!("margin_for_80_pct: {:+.4}", m80);
                        }
                        println!("recommendation: {} ({})", rec.as_str(), rec_reason);
                    }
                    Ok(0)
                }
                Err(refusal) => {
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&refusal)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!("{refusal}");
                    }
                    Ok(1)
                }
            }
        }

        SubCommand::Doctor {
            ref tool,
            ref item,
            no_path_search,
        } => {
            let filter_tool = match tool {
                Some(t) => {
                    Some(Provider::from_str(t).map_err(|e| CliError::BadArgs(e.to_string()))?)
                }
                None => None,
            };

            let mut ledger = Ledger::open(&home).map_err(|e| CliError::Failed(e.to_string()))?;
            let attestations = load_attest_store_from_ledger(&ledger)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            let mut cfg = DoctorConfig {
                allow_live: false, // Offline safe: NEVER invoke live vendor plans!
                filter_tool,
                filter_item: item.clone(),
                ..DoctorConfig::default()
            };
            if no_path_search {
                cfg.search_paths = Vec::new();
                cfg.tool_bins = BTreeMap::new();
            }

            let report = run_doctor(&cfg, &attestations);
            record_doctor_report_to_ledger(&mut ledger, &report)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                print!("{}", format_doctor_report(&report));
            }
            Ok(report.exit_code)
        }

        SubCommand::Attest { ref args, ref note } => {
            let mut ledger = Ledger::open(&home).map_err(|e| CliError::Failed(e.to_string()))?;
            match args.len() {
                0 => {
                    let store = load_attest_store_from_ledger(&ledger)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&store)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        print!("{}", store.format_table(Utc::now()));
                    }
                    Ok(0)
                }
                3 => {
                    let provider = Provider::from_str(&args[0])
                        .map_err(|e| CliError::BadArgs(e.to_string()))?;
                    let subject = AttestSubject::from_str(&args[1])
                        .map_err(|e| CliError::BadArgs(e.to_string()))?;
                    let rec = record_attest_to_ledger(
                        &mut ledger,
                        provider,
                        subject,
                        &args[2],
                        note.as_deref(),
                    )
                    .map_err(|e| CliError::BadArgs(e.to_string()))?;
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&rec)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!(
                            "recorded {} {} = {} at {}",
                            rec.provider,
                            rec.subject,
                            rec.value,
                            rec.recorded_at.to_rfc3339()
                        );
                    }
                    Ok(0)
                }
                _ => Err(CliError::BadArgs(
                    "usage: hx attest [<provider> <subject> <value>] [--note TEXT]".to_string(),
                )),
            }
        }

        SubCommand::Status { morning } => {
            let now = Utc::now();
            if morning {
                let mv =
                    build_morning_view(&home, now).map_err(|e| CliError::Failed(e.to_string()))?;
                let _ = write_morning_view_file(&home, &mv);
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&mv)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    print!("{}", mv.markdown);
                }
            } else {
                let view =
                    read_status_view(&home, now).map_err(|e| CliError::Failed(e.to_string()))?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&view)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    print!("{}", format_status_one_screen(&view));
                }
            }
            Ok(0)
        }

        SubCommand::Lease { ref duration } => {
            let now = Utc::now();
            match duration {
                None => {
                    let view = read_status_view(&home, now)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "until": view.controls.lease_expires_at,
                                "remaining_secs": view.controls.lease_remaining_secs,
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        match (
                            view.controls.lease_expires_at,
                            view.controls.lease_remaining_secs,
                        ) {
                            (Some(until), Some(rem)) if rem > 0 => {
                                println!(
                                    "lease active: {} remaining (until {until})",
                                    format_duration_short(Duration::seconds(rem))
                                );
                            }
                            (Some(until), Some(_)) => {
                                println!("lease expired (ended at {until})");
                            }
                            _ => println!("no active lease"),
                        }
                    }
                    Ok(0)
                }
                Some(arg) if arg.eq_ignore_ascii_case("off") => {
                    let resp = send_owner_command(
                        &home,
                        OwnerCommand::Lease {
                            duration_secs: None,
                            off: true,
                        },
                        now,
                        StdDuration::from_secs(15),
                    )
                    .map_err(map_control_err)?;
                    print_control_response(&resp, json_mode)?;
                    Ok(if resp.ok { 0 } else { 1 })
                }
                Some(arg) => {
                    let dur = parse_duration_str(arg).ok_or_else(|| {
                        CliError::BadArgs(format!(
                            "cannot parse lease duration '{arg}': expected e.g. 24h, 12h, 30m, or off"
                        ))
                    })?;
                    let resp = send_owner_command(
                        &home,
                        OwnerCommand::Lease {
                            duration_secs: Some(dur.num_seconds()),
                            off: false,
                        },
                        now,
                        StdDuration::from_secs(15),
                    )
                    .map_err(map_control_err)?;
                    print_control_response(&resp, json_mode)?;
                    Ok(if resp.ok { 0 } else { 1 })
                }
            }
        }

        SubCommand::Pause { ref provider } => {
            if let Some(ref p) = provider {
                Provider::from_str(p).map_err(|e| CliError::BadArgs(e.to_string()))?;
            }
            let resp = send_owner_command(
                &home,
                OwnerCommand::Pause {
                    provider: provider.clone(),
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Resume { ref provider } => {
            if let Some(ref p) = provider {
                Provider::from_str(p).map_err(|e| CliError::BadArgs(e.to_string()))?;
            }
            let resp = send_owner_command(
                &home,
                OwnerCommand::Resume {
                    provider: provider.clone(),
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Drain => {
            let resp = send_owner_command(
                &home,
                OwnerCommand::Drain,
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Stop => {
            let resp = send_owner_command(
                &home,
                OwnerCommand::Stop,
                Utc::now(),
                StdDuration::from_secs(30),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Ask {
            ref kind,
            ref pool,
            target,
            ref class,
            ref text,
        } => {
            if !matches!(kind.as_str(), "account" | "build" | "lift" | "combine") {
                return Err(CliError::BadArgs(format!(
                    "invalid --kind '{kind}': expected account, build, lift, or combine"
                )));
            }
            if !matches!(class.as_str(), "open" | "private") {
                return Err(CliError::BadArgs(format!(
                    "invalid --class '{class}': expected open or private"
                )));
            }
            let statement = text.join(" ");
            let resp = send_owner_command(
                &home,
                OwnerCommand::Ask {
                    kind: kind.clone(),
                    statement,
                    pool: pool.clone(),
                    target,
                    class: class.clone(),
                    reopen_closure: None,
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Pin { ref question, off } => {
            let resp = send_owner_command(
                &home,
                OwnerCommand::Pin {
                    question_id: question.clone(),
                    off,
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Drop {
            ref question,
            ref reason,
        } => {
            let resp = send_owner_command(
                &home,
                OwnerCommand::Drop {
                    question_id: question.clone(),
                    reason: reason.clone(),
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Reopen {
            ref target,
            ref reason,
        } => {
            let resp = send_owner_command(
                &home,
                OwnerCommand::Reopen {
                    target_id: target.clone(),
                    reason: reason.clone(),
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Import {
            ref notes_file,
            dry_run,
        } => {
            let notes_text = fs::read_to_string(notes_file).map_err(|e| {
                CliError::Failed(format!("failed to read {}: {e}", notes_file.display()))
            })?;
            let _lock = if dry_run {
                None
            } else {
                Some(SupervisorLock::acquire(&home).map_err(map_control_err)?)
            };
            let mut ledger = Ledger::open(&home).map_err(|e| CliError::Failed(e.to_string()))?;
            let report = import_notes(&mut ledger, &notes_text, dry_run)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "import{}: kept={} downgraded={} dropped={}",
                    if dry_run { " (dry-run)" } else { "" },
                    report.kept,
                    report.downgraded,
                    report.dropped
                );
                for d in &report.dropped_records {
                    println!("  dropped line {}: {}", d.line, d.reason);
                }
            }
            Ok(0)
        }

        SubCommand::Class {
            ref record,
            ref class,
            ref to_family,
            ref reason,
        } => {
            if PrivacyClass::parse(class).is_err() {
                return Err(CliError::BadArgs(format!(
                    "invalid class '{class}': expected open, private, or sealed"
                )));
            }
            if let Some(ref fam) = to_family {
                if !matches!(fam.as_str(), "claude" | "gpt" | "gemini") {
                    return Err(CliError::BadArgs(format!(
                        "invalid --to-family '{fam}': expected claude, gpt, or gemini"
                    )));
                }
            }
            let resp = send_owner_command(
                &home,
                OwnerCommand::Class {
                    record_id: record.clone(),
                    new_class: class.clone(),
                    to_family: to_family.clone(),
                    reason: reason.clone(),
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            print_control_response(&resp, json_mode)?;
            Ok(if resp.ok { 0 } else { 1 })
        }

        SubCommand::Approve {
            ref tree_hash,
            ref expires,
            ref condition,
            ref revoke,
            ref standing,
            ref release,
            ref reason,
        } => handle_approve_command(
            &home,
            tree_hash.as_deref(),
            expires.as_deref(),
            condition.as_deref(),
            revoke.as_deref(),
            standing.as_deref(),
            release.as_deref(),
            reason.as_deref(),
            json_mode,
        ),

        SubCommand::Test { ref target } => match target {
            TestCommand::Pack { directory } => {
                let report =
                    run_pack_conformance(directory).map_err(|e| CliError::Failed(e.to_string()))?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    for check in &report.checks {
                        let st = match check.status {
                            CheckStatus::Pass => "pass",
                            CheckStatus::Fail => "fail",
                            CheckStatus::NotRun => "not run",
                        };
                        println!("{:<8} {:<7} {}", check.name, st, check.detail);
                    }
                }
                Ok(if report.passed { 0 } else { 1 })
            }
            TestCommand::M0 {
                test_id,
                real_pack,
                fixtures,
                toy_pack,
            } => {
                let toy_pack_raw = match toy_pack {
                    Some(p) => p.clone(),
                    None => resolve_pack(&cli, &home)?,
                };
                let toy_pack_dir = std::fs::canonicalize(&toy_pack_raw).unwrap_or(toy_pack_raw);
                let real_pack_dir = real_pack
                    .as_ref()
                    .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
                let opts = M0RunOptions {
                    toy_pack_dir,
                    real_pack_dir,
                    fixtures_dir: fixtures.clone(),
                    hx_eval_bin: find_hx_eval_binary(),
                };
                let results = run_m0_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&results)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    for r in &results {
                        println!("{} {:<7} {}", r.id, r.status.as_str(), r.reason);
                    }
                }
                let all_pass = results.iter().all(|r| r.status == TestStatus::Pass);
                Ok(if all_pass { 0 } else { 1 })
            }
            TestCommand::M1 {
                test_id,
                night_ledger,
                toy_pack,
            } => {
                let toy_pack_raw = match toy_pack {
                    Some(p) => p.clone(),
                    None => resolve_pack(&cli, &home)?,
                };
                let toy_pack_dir = std::fs::canonicalize(&toy_pack_raw).unwrap_or(toy_pack_raw);
                let opts = M1RunOptions {
                    toy_pack_dir,
                    night_ledger_dir: night_ledger.clone(),
                    hx_eval_bin: find_hx_eval_binary(),
                    hx_stub_bin: find_sibling_binary("hx-stub", "HX_STUB_BIN"),
                    hx_ask_bin: find_sibling_binary("hx-ask", "HX_ASK_BIN"),
                };
                let results = run_m1_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&results)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    for r in &results {
                        println!("{} {:<7} {}", r.id, r.status.as_str(), r.reason);
                    }
                }
                let all_pass = results.iter().all(|r| r.status == TestStatus::Pass);
                Ok(if all_pass { 0 } else { 1 })
            }
            TestCommand::M2 {
                test_id,
                real_soak,
                toy_pack,
            } => {
                let toy_pack_raw = match toy_pack {
                    Some(p) => p.clone(),
                    None => resolve_pack(&cli, &home)?,
                };
                let toy_pack_dir = std::fs::canonicalize(&toy_pack_raw).unwrap_or(toy_pack_raw);
                let opts = M2RunOptions {
                    toy_pack_dir,
                    real_soak_dir: real_soak.clone(),
                    hx_eval_bin: find_hx_eval_binary(),
                    hx_stub_bin: find_sibling_binary("hx-stub", "HX_STUB_BIN"),
                    hx_ask_bin: find_sibling_binary("hx-ask", "HX_ASK_BIN"),
                };
                let results = run_m2_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&results)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    for r in &results {
                        println!("{} {:<7} {}", r.id, r.status.as_str(), r.reason);
                    }
                }
                let all_pass = results.iter().all(|r| r.status == TestStatus::Pass);
                Ok(if all_pass { 0 } else { 1 })
            }
            TestCommand::M3 {
                test_id,
                real_fixtures,
                toy_pack,
            } => {
                let toy_pack_raw = match toy_pack {
                    Some(p) => p.clone(),
                    None => resolve_pack(&cli, &home)?,
                };
                let toy_pack_dir = std::fs::canonicalize(&toy_pack_raw).unwrap_or(toy_pack_raw);
                let opts = M3RunOptions {
                    toy_pack_dir,
                    real_fixtures_dir: real_fixtures.clone(),
                    hx_eval_bin: find_hx_eval_binary(),
                    hx_stub_bin: find_sibling_binary("hx-stub", "HX_STUB_BIN"),
                    hx_ask_bin: find_sibling_binary("hx-ask", "HX_ASK_BIN"),
                };
                let results = run_m3_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&results)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    for r in &results {
                        println!("{} {:<7} {}", r.id, r.status.as_str(), r.reason);
                    }
                }
                let all_pass = results.iter().all(|r| r.status == TestStatus::Pass);
                Ok(if all_pass { 0 } else { 1 })
            }
            TestCommand::M4 { test_id, sim_pack } => {
                let sim_pack_raw = match sim_pack {
                    Some(p) => p.clone(),
                    None => resolve_sim_pack()?,
                };
                let sim_pack_dir = std::fs::canonicalize(&sim_pack_raw).unwrap_or(sim_pack_raw);
                let opts = M4RunOptions {
                    sim_pack_dir,
                    hx_eval_bin: find_hx_eval_binary(),
                };
                let results = run_m4_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&results)
                            .map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    for r in &results {
                        println!("{} {:<7} {}", r.id, r.status.as_str(), r.reason);
                    }
                }
                let all_pass = results.iter().all(|r| r.status == TestStatus::Pass);
                Ok(if all_pass { 0 } else { 1 })
            }
        },
    }
}

fn resolve_sim_pack() -> Result<PathBuf, CliError> {
    let local_sim = PathBuf::from("packs/sim");
    if local_sim.join("pack.toml").is_file() {
        return Ok(local_sim);
    }
    let manifest_sim = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sim");
    if manifest_sim.join("pack.toml").is_file() {
        return Ok(manifest_sim);
    }
    Err(CliError::Failed(
        "could not locate second pack packs/sim (pass --sim-pack <dir>)".to_string(),
    ))
}

#[allow(clippy::too_many_arguments)]
fn handle_approve_command(
    home: &Path,
    tree_hash: Option<&str>,
    expires: Option<&str>,
    condition: Option<&str>,
    revoke: Option<&str>,
    standing: Option<&str>,
    explicit_release: Option<&str>,
    reason: Option<&str>,
    json_mode: bool,
) -> Result<i32, CliError> {
    // Reject mutually conflicting modes with exit code 2 (BadArgs).
    let mode_count = usize::from(tree_hash.is_some())
        + usize::from(revoke.is_some())
        + usize::from(standing.is_some());
    if mode_count > 1 {
        return Err(CliError::BadArgs(
            "specify only one of <tree-hash>, --revoke <tree-hash>, or --standing on|off"
                .to_string(),
        ));
    }

    let now = Utc::now();

    // 1. List mode (no args): list staged releases and approvals + standing rule.
    if mode_count == 0 {
        if expires.is_some() || condition.is_some() {
            return Err(CliError::BadArgs(
                "--expires and --if require <tree-hash> or --standing on".to_string(),
            ));
        }
        let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let standing_rule =
            current_standing_rule(&ledger).map_err(|e| CliError::Failed(e.to_string()))?;
        let releases = list_all_releases(&ledger)?;

        let mut detailed = Vec::new();
        for rec in &releases {
            let approval = load_release_approval(&ledger, &rec.id).ok().flatten();
            detailed.push(serde_json::json!({
                "id": rec.id,
                "tree": rec.tree,
                "state": rec.state.as_str(),
                "chance": rec.chance,
                "export_report_hash": rec.export_report_hash,
                "official_id": rec.official_id,
                "changed_at": rec.changed_at,
                "approval": approval,
            }));
        }

        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "standing_rule": standing_rule,
                    "releases": detailed,
                }))
                .map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!(
                "standing_rule: {}{}{}",
                if standing_rule.enabled { "on" } else { "off" },
                standing_rule
                    .expires_at
                    .map(|e| format!(" expires={}", e.to_rfc3339()))
                    .unwrap_or_default(),
                standing_rule
                    .condition
                    .map(|c| format!(" if=\"{}\"", c.to_expr()))
                    .unwrap_or_default()
            );
            if releases.is_empty() {
                println!("releases: none");
            } else {
                println!("releases:");
                for rec in &releases {
                    let app_str = match load_release_approval(&ledger, &rec.id).ok().flatten() {
                        Some(a) if !a.revoked => format!(
                            " approved_until={}{}",
                            a.expires_at.to_rfc3339(),
                            a.condition
                                .map(|c| format!(" if=\"{}\"", c.to_expr()))
                                .unwrap_or_default()
                        ),
                        Some(_) => " approval=revoked".to_string(),
                        None => String::new(),
                    };
                    let ch_str = rec
                        .chance
                        .map(|c| format!(" chance={:.1}%", c * 100.0))
                        .unwrap_or_default();
                    println!(
                        "  {} tree={} state={}{}{}",
                        rec.id,
                        rec.tree,
                        rec.state.as_str(),
                        ch_str,
                        app_str
                    );
                }
            }
        }
        return Ok(0);
    }

    // 2. Standing rule mode: `--standing on|off`.
    if let Some(st_val) = standing {
        let enabled = match st_val {
            "on" => true,
            "off" => false,
            other => {
                return Err(CliError::BadArgs(format!(
                    "invalid --standing value '{other}': expected 'on' or 'off'"
                )));
            }
        };
        let expires_at = match expires {
            Some(s) => Some(parse_rfc3339_utc(s)?),
            None => None,
        };
        if enabled && (expires_at.is_none() || condition.is_none()) {
            return Err(CliError::BadArgs(
                "--standing on requires both --expires <rfc3339> and --if \"chance >= <number>\""
                    .to_string(),
            ));
        }
        let parsed_cond = match condition {
            Some(expr) => {
                Some(ApprovalCondition::parse(expr).map_err(|e| CliError::Failed(e.to_string()))?)
            }
            None => None,
        };
        let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let rule = set_standing_rule(&mut ledger, "owner", enabled, expires_at, parsed_cond, now)
            .map_err(|e| CliError::Failed(e.to_string()))?;

        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&rule).map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!(
                "standing approval rule: {}{}{}",
                if rule.enabled { "on" } else { "off" },
                rule.expires_at
                    .map(|e| format!(" expires={}", e.to_rfc3339()))
                    .unwrap_or_default(),
                rule.condition
                    .map(|c| format!(" if=\"{}\"", c.to_expr()))
                    .unwrap_or_default()
            );
        }
        return Ok(0);
    }

    // 3. Revoke mode: `--revoke <tree-hash>`.
    if let Some(revoke_tree) = revoke {
        let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let release_id =
            find_release_for_tree(&ledger, revoke_tree, explicit_release, &["approved"])?;
        let revoke_reason = reason.unwrap_or("owner_revoked");
        revoke_approval(
            &mut ledger,
            "owner",
            &release_id,
            revoke_tree,
            revoke_reason,
        )
        .map_err(|e| CliError::Failed(e.to_string()))?;
        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "release_id": release_id,
                    "tree": revoke_tree,
                    "state": "staged",
                    "revoked": true,
                    "reason": revoke_reason,
                }))
                .map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!(
                "revoked approval for release={} tree={} (returned to staged; reason={})",
                release_id, revoke_tree, revoke_reason
            );
        }
        return Ok(0);
    }

    // 4. Per-tree approve mode: `hx approve <tree-hash> --expires <rfc3339> [--if "..."]`.
    let hash = tree_hash.expect("tree_hash present");
    let expires_str = expires.ok_or_else(|| {
        CliError::BadArgs("hx approve <tree-hash> requires --expires <rfc3339>".to_string())
    })?;
    let expires_at = parse_rfc3339_utc(expires_str)?;
    let parsed_cond = match condition {
        Some(expr) => {
            Some(ApprovalCondition::parse(expr).map_err(|e| CliError::Failed(e.to_string()))?)
        }
        None => None,
    };

    let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
    let release_id =
        find_release_for_tree(&ledger, hash, explicit_release, &["staged", "approved"])?;
    let approval = approve_tree(
        &mut ledger,
        "owner",
        &release_id,
        hash,
        expires_at,
        parsed_cond,
        now,
    )
    .map_err(|e| CliError::Failed(e.to_string()))?;

    let rec = load_release(&ledger, &release_id)
        .map_err(|e| CliError::Failed(e.to_string()))?
        .ok_or_else(|| {
            CliError::Failed(format!("release '{release_id}' not found after approval"))
        })?;

    let export_report: Option<ExportReport> = rec
        .export_report_hash
        .as_deref()
        .and_then(|h| ledger.read_blob(h).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());

    let (rec_str, rec_reason) = match rec.chance {
        Some(p_now) => {
            let (r, why) = decide_d39(p_now, p_now, 0.0, 0.0);
            (r.as_str().to_string(), why)
        }
        None => (
            "unknown".to_string(),
            "no live chance recorded on release yet (run `hx chance`)".to_string(),
        ),
    };

    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "release_id": release_id,
                "tree": approval.tree,
                "state": rec.state.as_str(),
                "expires": approval.expires_at.to_rfc3339(),
                "condition": approval.condition.map(ApprovalCondition::to_expr),
                "chance": rec.chance,
                "recommendation": rec_str,
                "recommendation_reason": rec_reason,
                "export_report": export_report.as_ref().map(|er| serde_json::json!({
                    "files": er.files.iter().map(|f| &f.path).collect::<Vec<_>>(),
                    "left_out": er.left_out,
                    "credits": er.credits,
                    "becomes_open": er.becomes_open,
                })),
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!("approved release={} tree={}", release_id, approval.tree);
        println!("expires: {}", approval.expires_at.to_rfc3339());
        if let Some(cond) = approval.condition {
            println!("condition: {}", cond.to_expr());
        }
        if let Some(ref er) = export_report {
            println!(
                "export: {} file(s) ({} left out), {} credit(s), becomes_open={:?}",
                er.files.len(),
                er.left_out,
                er.credits.len(),
                er.becomes_open
            );
        }
        if let Some(ch) = rec.chance {
            println!("chance: {:.4} ({:.1}%)", ch, ch * 100.0);
        } else {
            println!("chance: not recorded yet");
        }
        println!("recommendation: {} ({})", rec_str, rec_reason);
    }

    Ok(0)
}

fn parse_rfc3339_utc(s: &str) -> Result<DateTime<Utc>, CliError> {
    DateTime::parse_from_rfc3339(s.trim())
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            CliError::BadArgs(format!(
                "invalid RFC3339 timestamp '{s}' for --expires: {e}"
            ))
        })
}

fn list_all_releases(ledger: &Ledger) -> Result<Vec<ReleaseRecord>, CliError> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT id FROM release ORDER BY changed_at DESC, id DESC")
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(rec) = load_release(ledger, &id).map_err(|e| CliError::Failed(e.to_string()))? {
            out.push(rec);
        }
    }
    Ok(out)
}

fn find_release_for_tree(
    ledger: &Ledger,
    tree_hash: &str,
    explicit_release: Option<&str>,
    allowed_states: &[&str],
) -> Result<String, CliError> {
    if let Some(rid) = explicit_release {
        return Ok(rid.to_string());
    }
    let releases = list_all_releases(ledger)?;
    if let Some(found) = releases
        .iter()
        .find(|r| r.tree == tree_hash && allowed_states.contains(&r.state.as_str()))
    {
        return Ok(found.id.clone());
    }
    Err(CliError::Failed(format!(
        "no release in state [{}] found for tree hash '{}'",
        allowed_states.join(", "),
        tree_hash
    )))
}

fn print_control_response(
    resp: &hx_bench::supervisor::ControlResponse,
    json_mode: bool,
) -> Result<(), CliError> {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!("{}", resp.message);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_m0_subcommands() {
        assert!(matches!(
            Cli::try_parse_from(["hx", "measure", "HEAD", "--kind", "candidate", "--wait"])
                .unwrap()
                .command,
            SubCommand::Measure { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "chance", "abc123"])
                .unwrap()
                .command,
            SubCommand::Chance { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "doctor", "--tool", "claude", "--item", "D-18"])
                .unwrap()
                .command,
            SubCommand::Doctor { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "attest", "claude", "overflow", "off"])
                .unwrap()
                .command,
            SubCommand::Attest { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "pack", "packs/toy"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::Pack { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m0", "M0-T03"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M0 { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m1", "M1-T01"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M1 { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "status", "--morning"])
                .unwrap()
                .command,
            SubCommand::Status { morning: true }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "lease", "24h"]).unwrap().command,
            SubCommand::Lease { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "pause", "--provider", "claude"])
                .unwrap()
                .command,
            SubCommand::Pause { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "resume"]).unwrap().command,
            SubCommand::Resume { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "drain"]).unwrap().command,
            SubCommand::Drain
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "stop"]).unwrap().command,
            SubCommand::Stop
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "ask", "--kind", "build", "--pool", "alpha", "Try X"])
                .unwrap()
                .command,
            SubCommand::Ask { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "pin", "q1", "--off"])
                .unwrap()
                .command,
            SubCommand::Pin { off: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "drop", "q1", "--reason", "done"])
                .unwrap()
                .command,
            SubCommand::Drop { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "reopen", "c1", "--reason", "new fact"])
                .unwrap()
                .command,
            SubCommand::Reopen { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "import", "notes.md", "--dry-run"])
                .unwrap()
                .command,
            SubCommand::Import { dry_run: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "hx",
                "class",
                "q1",
                "sealed",
                "--to-family",
                "claude",
                "--reason",
                "owner seal"
            ])
            .unwrap()
            .command,
            SubCommand::Class { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m2", "M2-T01"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M2 { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "hx",
                "approve",
                "abc123",
                "--expires",
                "2030-01-01T00:00:00Z",
                "--if",
                "chance >= 0.85"
            ])
            .unwrap()
            .command,
            SubCommand::Approve { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m3", "M3-T01"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M3 { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m4", "M4-T01"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M4 { .. }
            }
        ));
    }
}
