//! `hx` CLI binary (`docs/spec/09-owner-controls.md`, M0).
//!
//! Exit codes:
//! - 0: success / all tests passed / no blocking doctor item is `no` or `unknown`
//! - 1: refused / failed / `not run` (in `hx test`) / blocking doctor item failed or unknown
//! - 2: wrong command line arguments

mod m0_tests;

use chrono::Utc;
use clap::{Parser, Subcommand};
use hx_bench::bench::{BenchService, MeasureRequest, MeasureSeriesResult};
use hx_bench::common::BuildUse;
use hx_bench::doctor::{
    format_doctor_report, load_attest_store_from_ledger, record_attest_to_ledger,
    record_doctor_report_to_ledger, run_doctor, AttestSubject, DoctorConfig, Provider,
};
use hx_bench::eval_agent::EvalAgent;
use hx_core::{run_pack_conformance, CheckStatus, Ledger};
use m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestStatus};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Error)]
enum CliError {
    #[error("{0}")]
    BadArgs(String),
    #[error("{0}")]
    Failed(String),
}

impl CliError {
    fn exit_code(&self) -> i32 {
        match self {
            Self::BadArgs(_) => 2,
            Self::Failed(_) => 1,
        }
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
        } => {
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
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        let c = &report.chance;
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
        },
    }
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
    }
}
