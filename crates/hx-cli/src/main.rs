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
mod m5_tests;
mod m6_tests;

use chrono::{DateTime, Duration, Utc};
use clap::{Parser, Subcommand};
use hx_adapters::clock::SystemClock;
use hx_bench::audit::{AuditCaseSource, AuditEntryCase, AuditOwnerPair, AuditVault};
use hx_bench::bench::{BenchService, MeasureRequest, MeasureSeriesResult};
use hx_bench::common::{BenchError, BuildUse};
use hx_bench::debrief::{
    run_leg_debrief, DebriefLaunchContext, DebriefProviderRunner, DebriefSessionOutput,
    DebriefTurn, StubDebriefRunner,
};
use hx_bench::doctor::{
    format_doctor_report, load_attest_store_from_ledger, record_attest_to_ledger,
    record_doctor_report_to_ledger, run_doctor, AttestSubject, DoctorConfig, Provider,
};
use hx_bench::eval_agent::EvalAgent;
use hx_bench::judge_suite::{
    build_judge_lock_from_disk, declare_exploit, is_judge_frozen, lock_judge,
    record_suite_report_and_maybe_mark_tested, rule_on_judge_issue, run_pairwise_judge_suite,
    PairwiseSuiteConfig,
};
use hx_bench::morning::{
    build_morning_view, format_duration_short, format_status_one_screen, parse_duration_str,
    read_status_view, write_morning_view_file,
};
use hx_bench::pairwise::{
    load_toy_taste_anchors, normalize_item_text, run_blind_rate_session, AnchorItem, AnchorPair,
    AnchorSet, NormalizedItem, OwnerRatingBudget,
};
use hx_bench::strategist_runner::{
    StrategistRunner, StrategistRunnerConfig, StrategistSessionContext, StrategistSessionResponse,
    StrategistSessionRunner,
};
use hx_bench::supervisor::{send_owner_command, OwnerCommand, SupervisorLock};
use hx_core::{
    accept_proposal, adopt_measurement_plan, amend_charter, build_hard_ledger_header,
    build_team_feed, charter_from_pack, close_charter, effective_strategist_mode, import_notes,
    is_strategist_enabled, list_proposals, load_charter, record_charter, reject_proposal,
    run_pack_conformance, set_strategist_enabled, set_strategist_mode, sha256_hex,
    validate_measurement_plan, Charter, CharterState, CheckStatus, DoneEvidence, JudgeKind,
    JudgeState, Ledger, LockedAnchors, LockedExploit, Pack, PrivacyClass, StrategistMode,
};
use hx_judge::PairChoice;
use hx_release::actuator::{
    approve_action, approve_block, confirm_manual_action, import_observations, list_actions,
    load_observations, record_action_terms_attestation, revoke_action_approval, ActionState,
};
use hx_release::approval::{
    approve_tree, current_standing_rule, load_release_approval, revoke_approval, set_standing_rule,
    ApprovalCondition,
};
use hx_release::blocks::{build_goal_show_report, format_goal_show, run_j01_null_blocks_test};
use hx_release::controller::{load_release, ReleaseRecord};
use hx_release::export::ExportReport;
use hx_release::rule::decide_d39;
use m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestStatus};
use m1_tests::{find_sibling_binary, run_m1_suite, M1RunOptions};
use m2_tests::{run_m2_suite, M2RunOptions};
use m3_tests::{run_m3_suite, M3RunOptions};
use m4_tests::{run_m4_suite, M4RunOptions};
use m5_tests::{run_m5_suite, M5RunOptions};
use m6_tests::{run_m6_suite, M6RunOptions};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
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

    /// Approve one staged tree/action hash or block hash, revoke an approval, configure the
    /// standing rule, or list staged releases, actions and approvals (D40, M3-04, M5-15).
    Approve {
        /// Exact tree hash or action payload hash to approve (omit to list staged releases & actions).
        tree_hash: Option<String>,
        /// Approve all actions of a `blocks` job by its deterministic block hash (M5).
        #[arg(long)]
        block: Option<String>,
        /// Required RFC3339 expiry timestamp for approval or `--standing on`.
        #[arg(long)]
        expires: Option<String>,
        /// Optional live condition (v1: `"chance >= <number>"`).
        #[arg(long = "if")]
        condition: Option<String>,
        /// Withdraw an existing approval for `<tree-hash>` or `<action-hash>` before sending.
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

    /// Manage goal charters (`new`, `show`, `amend`, `close`; D42, M5).
    Goal {
        #[command(subcommand)]
        action: GoalCommand,
    },

    /// Inspect, adopt, test, lock, and rule on judges (D43–D49, M5).
    Judge {
        #[command(subcommand)]
        action: JudgeCommand,
    },

    /// Blindly rate anchor, fresh, or promotion pairs within the charter's weekly minutes budget (D51, M5).
    Rate {
        /// Anchor set ID to rate (defaults to the latest anchor set in the ledger).
        #[arg(long)]
        set: Option<String>,
        /// Cap this rating session to at most N minutes (further bounded by charter weekly budget).
        #[arg(long)]
        minutes: Option<f64>,
        /// Non-interactive answers file (JSON array/map or lines of `a`/`b`/`tie`) for stub owner testing.
        #[arg(long)]
        answers: Option<PathBuf>,
        /// Deterministic presentation seed for blind pair ordering and left/right flips.
        #[arg(long, default_value_t = 0x5241_5445)]
        seed: u64,
        /// Optional goal ID override (defaults to the anchor set's goal).
        #[arg(long)]
        goal: Option<String>,
    },

    /// List staged/waiting world actions or confirm manual completion (`list`, `done`; D54, M5).
    Act {
        #[command(subcommand)]
        action: ActCommand,
    },

    /// Import external metric readings from an owner export (`import`; D53, M5).
    Observe {
        #[command(subcommand)]
        action: ObserveCommand,
    },

    /// Chronological read-only stream of leg outcomes, verdicts, unembargoed cards, surprises,
    /// base promotions, closures, and waiting proposals (works with supervisor down; D63, M6).
    Feed {
        /// Optional goal ID filter.
        #[arg(long)]
        goal: Option<String>,
        /// Optional RFC3339 lower-bound timestamp filter.
        #[arg(long)]
        since: Option<String>,
        /// Keep polling the ledger view for new items.
        #[arg(long)]
        follow: bool,
        /// Optional poll limit when `--follow` is active (for non-blocking tests).
        #[arg(long = "max-polls", hide = true)]
        max_polls: Option<usize>,
    },

    /// Direct owner 1-on-1 controls on legs (`debrief`; D63, M6).
    Leg {
        #[command(subcommand)]
        action: LegCommand,
    },

    /// Interactive conversation with a goal's persistent strategist (D59–D64, M6).
    Talk {
        /// Goal ID (defaults to latest recorded goal).
        goal: Option<String>,
        /// Owner message for a non-interactive/single-turn talk invocation.
        #[arg(long)]
        message: Option<String>,
        /// Override cleared provider (defaults to charter strategist provider or `claude`).
        #[arg(long)]
        provider: Option<String>,
        /// Run offline deterministic stub session (zero real model calls).
        #[arg(long)]
        stub: bool,
    },

    /// Inspect, accept, or reject staged strategist proposals (`list`, `accept`, `reject`; D61, M6).
    Proposal {
        #[command(subcommand)]
        action: ProposalCommand,
    },

    /// Inspect or configure the optional per-goal strategist (`status`, `enable`, `disable`, `mode`, `reset`; D59–D64, M6).
    Strategist {
        #[command(subcommand)]
        action: StrategistCommand,
    },

    /// Launch the interactive Precision Mission Control Terminal UI (alias: `hx ui`).
    #[command(visible_alias = "ui")]
    Tui {
        /// Launch an interactive demo mission seeded in a clean temporary ledger.
        #[arg(long)]
        demo: bool,
        /// Periodic ledger refresh interval in milliseconds.
        #[arg(long = "refresh-ms", default_value_t = 2000)]
        refresh_ms: u64,
    },

    /// Run pack conformance checks or milestone acceptance tests.
    Test {
        #[command(subcommand)]
        target: TestCommand,
    },
}

#[derive(Debug, Subcommand)]
enum LegCommand {
    /// Open a direct one-way isolated 1-on-1 debrief with a `closed`, `waiting`, or `lost` leg.
    Debrief {
        /// Leg ID (e.g. `l9`). Refuses `running` legs with `leg_running`.
        leg: String,
        /// Owner prompt turn(s) (repeatable; reads stdin or uses default prompt in `--stub` mode).
        #[arg(long)]
        prompt: Vec<String>,
        /// Run offline deterministic stub session (zero real model calls).
        #[arg(long)]
        stub: bool,
        /// Simulate a tool without interactive resume support (exercises read-only fallback).
        #[arg(long = "no-resume")]
        no_resume: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ProposalCommand {
    /// List strategist proposals waiting for owner confirmation.
    List {
        /// Optional goal ID filter.
        #[arg(long)]
        goal: Option<String>,
        /// Show all proposals (including accepted/rejected), not only waiting (`staged`).
        #[arg(long)]
        all: bool,
    },
    /// Accept a staged strategist proposal (applies as owner-confirmed).
    Accept {
        /// Proposal ID (e.g. `pr1`).
        id: String,
    },
    /// Reject a staged strategist proposal.
    Reject {
        /// Proposal ID (e.g. `pr1`).
        id: String,
        /// Optional reason for rejecting.
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum StrategistCommand {
    /// Print enabled state, mode, provider, strategist_share used, last wake-up, notebook hash, and unsteered lane.
    Status {
        /// Goal ID (defaults to latest recorded goal).
        goal: Option<String>,
    },
    /// Enable the optional strategist for one goal (owner only).
    Enable {
        /// Goal ID.
        goal: String,
    },
    /// Disable the optional strategist for one goal (owner only).
    Disable {
        /// Goal ID.
        goal: String,
    },
    /// Set strategist authority mode (`propose` or `file`) for one goal (owner only).
    Mode {
        /// Goal ID.
        goal: String,
        /// Mode: `propose` or `file`.
        mode: String,
    },
    /// Compact and restart the strategist's rolling session from its ledger-anchored notebook.
    Reset {
        /// Goal ID.
        goal: String,
        /// Optional cleared provider override (defaults to charter strategist provider or `claude`).
        #[arg(long)]
        provider: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum GoalCommand {
    /// Record a new goal charter from `<charter.toml>` or derive one with `--from-pack`.
    New {
        /// Path to charter TOML file (omit when using `--from-pack`).
        charter_toml: Option<PathBuf>,
        /// Derive an implicit charter from the configured pack (`packs/toy` or `--pack`).
        #[arg(long = "from-pack")]
        from_pack: bool,
        /// Optional explicit goal ID (auto-generated `gN` when omitted).
        #[arg(long)]
        id: Option<String>,
    },
    /// Show goal statement, horizon, done rule & distance, budgets, judge state/trust/audit, relations, and forecast.
    Show {
        /// Goal ID (defaults to the latest recorded goal).
        goal: Option<String>,
    },
    /// Amend an existing goal charter (changes to done/actions/forbidden/limits supersede a locked judge).
    Amend {
        /// Goal ID to amend.
        goal: String,
        /// Path to updated charter TOML file.
        charter_toml: PathBuf,
        /// Reason for amending the charter.
        #[arg(long, default_value = "owner_amended")]
        reason: String,
    },
    /// Close a goal as `done`, `ended`, or `stopped` (`done` requires evidence matching `done_rule` origin & rung).
    Close {
        /// Goal ID to close.
        goal: String,
        /// Terminal state: `done`, `ended`, or `stopped`.
        #[arg(long, default_value = "done")]
        state: String,
        /// Optional reason for closing.
        #[arg(long)]
        reason: Option<String>,
        /// Optional explicit evidence metric for `--state done`.
        #[arg(long)]
        metric: Option<String>,
        /// Optional explicit evidence value for `--state done`.
        #[arg(long)]
        value: Option<f64>,
        /// Optional explicit evidence origin for `--state done` (`measured`, `observed`, `owner`, `graded`).
        #[arg(long)]
        origin: Option<String>,
        /// Optional explicit evidence rung for `--state done` (`outcome`, `leading`, `local`).
        #[arg(long)]
        rung: Option<String>,
        /// Optional supporting ledger record ID for `--state done`.
        #[arg(long)]
        record: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum JudgeCommand {
    /// List judges, states, trust/freeze status, audit uses, and open exploits/issues.
    List {
        /// Filter by goal ID.
        #[arg(long)]
        goal: Option<String>,
    },
    /// Show detailed status, suite report, trust, audit uses, exploits, and open issues for one judge.
    Show {
        /// Judge ID (e.g. `k1`).
        judge: String,
    },
    /// Owner adopts a validated measurement plan as the meaning of the goal.
    Adopt {
        /// Plan ID recorded in the ledger (e.g. `m1`).
        plan: String,
        /// Optional explicit judge ID (auto-generated `kN` when omitted).
        #[arg(long)]
        judge: Option<String>,
    },
    /// Run the judge test suite now and record `judge.tested`.
    Test {
        /// Judge ID to test.
        judge: String,
        /// Deterministic seed for suite resampling/simulations.
        #[arg(long, default_value_t = 0x4A54_4553)]
        seed: u64,
    },
    /// Lock a `tested` judge after displaying blind spots, declared exploits, and audit counts by source.
    Lock {
        /// Judge ID to lock.
        judge: String,
    },
    /// Owner ruling on a judge issue or exploit (`--uphold`, `--dismiss`, or `--declare`).
    Rule {
        /// Issue claim ID (e.g. `c1`) or exploit ID (e.g. `z1`).
        target: String,
        /// Uphold the issue (freezes acceptances and files `judge-build`) or keep exploit open for guarding.
        #[arg(long)]
        uphold: bool,
        /// Dismiss the issue (withdraws claim) or dismiss/declare exploit.
        #[arg(long)]
        dismiss: bool,
        /// Declare an open exploit as a known blind spot (`direction: over`).
        #[arg(long)]
        declare: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ActCommand {
    /// List staged, approved, handed, sent, done, refused, or unknown world actions.
    List {
        /// Optional goal ID filter.
        #[arg(long)]
        goal: Option<String>,
        /// Optional state filter (`staged`, `approved`, `sent`, `handed`, `done`, `refused`, `unknown`).
        #[arg(long)]
        state: Option<String>,
    },
    /// Confirm that a `manual`-mode action was published by hand with its outside ID.
    Done {
        /// Action ID (e.g. `a1`).
        action: String,
        /// Outside platform identifier returned when published.
        #[arg(long = "id")]
        outside_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum ObserveCommand {
    /// Import observations from an owner-exported JSON file (e.g. `past_posts.json`).
    Import {
        /// Path to the JSON export file.
        file: PathBuf,
        /// Prefix for generated observation IDs.
        #[arg(long, default_value = "obs-imp-")]
        prefix: String,
        /// Optional fixed horizon constraints as `metric=seconds` (repeatable).
        #[arg(long = "horizon")]
        horizons: Vec<String>,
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
    /// Run M5 acceptance tests (M5-T01..M5-T22) on toy, toy-taste, and toy-world packs.
    M5 {
        /// Optional test id or prefix (e.g. `M5-T01` .. `M5-T22`).
        test_id: Option<String>,
        /// Explicit path to `packs/toy`.
        #[arg(long = "toy-pack")]
        toy_pack: Option<PathBuf>,
        /// Explicit path to `packs/toy-taste`.
        #[arg(long = "toy-taste-pack")]
        toy_taste_pack: Option<PathBuf>,
        /// Explicit path to `packs/toy-world`.
        #[arg(long = "toy-world-pack")]
        toy_world_pack: Option<PathBuf>,
    },
    /// Run M6 acceptance tests (M6-T01..M6-T10) on toy, toy-taste, and toy-world packs with stub sessions.
    M6 {
        /// Optional test id or prefix (e.g. `M6-T01` .. `M6-T10`).
        test_id: Option<String>,
        /// Explicit path to `packs/toy`.
        #[arg(long = "toy-pack")]
        toy_pack: Option<PathBuf>,
        /// Explicit path to `packs/toy-taste`.
        #[arg(long = "toy-taste-pack")]
        toy_taste_pack: Option<PathBuf>,
        /// Explicit path to `packs/toy-world`.
        #[arg(long = "toy-world-pack")]
        toy_world_pack: Option<PathBuf>,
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
                    let action_terms = load_action_terms_attestations(&ledger)?;
                    if json_mode {
                        let mut val = serde_json::to_value(&store)
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("action_terms".to_string(), json!(action_terms));
                        }
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&val)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        print!("{}", store.format_table(Utc::now()));
                        if !action_terms.is_empty() {
                            println!("action_terms attestations:");
                            for rec in &action_terms {
                                println!(
                                    "  {:<12} action_terms = {} at {}",
                                    rec["provider"].as_str().unwrap_or(""),
                                    rec["value"].as_str().unwrap_or(""),
                                    rec["recorded_at"].as_str().unwrap_or("")
                                );
                            }
                        }
                    }
                    Ok(0)
                }
                3 => {
                    if args[1] == "action_terms" {
                        let target = args[0].trim();
                        let value = args[2].trim();
                        if target.is_empty() || value.is_empty() {
                            return Err(CliError::BadArgs(
                                "action_terms requires non-empty <action-type|provider> and <value>"
                                    .to_string(),
                            ));
                        }
                        if target.contains('@')
                            || value.contains('@')
                            || note.as_deref().is_some_and(|n| n.contains('@'))
                        {
                            return Err(CliError::BadArgs(
                                "attestation must never contain an account email or handle"
                                    .to_string(),
                            ));
                        }
                        let seq = record_action_terms_attestation(
                            &mut ledger,
                            "owner",
                            target,
                            value,
                            note.as_deref(),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                        let recorded_at = Utc::now().to_rfc3339();
                        if json_mode {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&json!({
                                    "provider": target,
                                    "subject": "action_terms",
                                    "value": value,
                                    "note": note,
                                    "seq": seq,
                                    "recorded_at": recorded_at,
                                }))
                                .map_err(|e| CliError::Failed(e.to_string()))?
                            );
                        } else {
                            println!(
                                "recorded {target} action_terms = {value} at {recorded_at} (seq={seq})"
                            );
                        }
                        return Ok(0);
                    }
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
                    "usage: hx attest [<provider|action_type> <subject> <value>] [--note TEXT]"
                        .to_string(),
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
            ref block,
            ref expires,
            ref condition,
            ref revoke,
            ref standing,
            ref release,
            ref reason,
        } => handle_approve_command(
            &home,
            tree_hash.as_deref(),
            block.as_deref(),
            expires.as_deref(),
            condition.as_deref(),
            revoke.as_deref(),
            standing.as_deref(),
            release.as_deref(),
            reason.as_deref(),
            json_mode,
        ),

        SubCommand::Goal { ref action } => handle_goal_command(&cli, &home, action, json_mode),

        SubCommand::Judge { ref action } => handle_judge_command(&cli, &home, action, json_mode),

        SubCommand::Rate {
            ref set,
            minutes,
            ref answers,
            seed,
            ref goal,
        } => handle_rate_command(
            &cli,
            &home,
            set.as_deref(),
            minutes,
            answers.as_deref(),
            seed,
            goal.as_deref(),
            json_mode,
        ),

        SubCommand::Act { ref action } => handle_act_command(&home, action, json_mode),

        SubCommand::Observe { ref action } => handle_observe_command(&home, action, json_mode),

        SubCommand::Feed {
            ref goal,
            ref since,
            follow,
            max_polls,
        } => handle_feed_command(
            &home,
            goal.as_deref(),
            since.as_deref(),
            follow,
            max_polls,
            json_mode,
        ),

        SubCommand::Leg { ref action } => handle_leg_command(&home, action, json_mode),

        SubCommand::Talk {
            ref goal,
            ref message,
            ref provider,
            stub,
        } => handle_talk_command(
            &home,
            goal.as_deref(),
            message.as_deref(),
            provider.as_deref(),
            stub,
            json_mode,
        ),

        SubCommand::Proposal { ref action } => handle_proposal_command(&home, action, json_mode),

        SubCommand::Strategist { ref action } => {
            handle_strategist_command(&home, action, json_mode)
        }

        SubCommand::Tui { demo, refresh_ms } => {
            let cfg = hx_tui::TuiConfig {
                home: home.clone(),
                demo,
                refresh_ms,
            };
            hx_tui::run_tui(cfg).map_err(|e| CliError::Failed(e.to_string()))?;
            Ok(0)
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
            TestCommand::M5 {
                test_id,
                toy_pack,
                toy_taste_pack,
                toy_world_pack,
            } => {
                let toy_raw = match toy_pack {
                    Some(p) => p.clone(),
                    None => resolve_pack(&cli, &home)?,
                };
                let taste_raw = match toy_taste_pack {
                    Some(p) => p.clone(),
                    None => resolve_named_pack("toy-taste")?,
                };
                let world_raw = match toy_world_pack {
                    Some(p) => p.clone(),
                    None => resolve_named_pack("toy-world")?,
                };
                let opts = M5RunOptions {
                    toy_pack_dir: std::fs::canonicalize(&toy_raw).unwrap_or(toy_raw),
                    toy_taste_pack_dir: std::fs::canonicalize(&taste_raw).unwrap_or(taste_raw),
                    toy_world_pack_dir: std::fs::canonicalize(&world_raw).unwrap_or(world_raw),
                };
                let results = run_m5_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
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
            TestCommand::M6 {
                test_id,
                toy_pack,
                toy_taste_pack,
                toy_world_pack,
            } => {
                let toy_raw = match toy_pack {
                    Some(p) => p.clone(),
                    None => resolve_pack(&cli, &home)?,
                };
                let taste_raw = match toy_taste_pack {
                    Some(p) => p.clone(),
                    None => resolve_named_pack("toy-taste")?,
                };
                let world_raw = match toy_world_pack {
                    Some(p) => p.clone(),
                    None => resolve_named_pack("toy-world")?,
                };
                let opts = M6RunOptions {
                    toy_pack_dir: std::fs::canonicalize(&toy_raw).unwrap_or(toy_raw),
                    toy_taste_pack_dir: std::fs::canonicalize(&taste_raw).unwrap_or(taste_raw),
                    toy_world_pack_dir: std::fs::canonicalize(&world_raw).unwrap_or(world_raw),
                };
                let results = run_m6_suite(test_id.as_deref(), &opts).map_err(CliError::BadArgs)?;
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

fn resolve_named_pack(name: &str) -> Result<PathBuf, CliError> {
    let local = PathBuf::from(format!("packs/{name}"));
    if local.join("pack.toml").is_file() {
        return Ok(local);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../packs/{name}"));
    if manifest.join("pack.toml").is_file() {
        return Ok(manifest);
    }
    Err(CliError::Failed(format!(
        "could not locate pack packs/{name} (pass --{name}-pack <dir>)"
    )))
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
    block_hash: Option<&str>,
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
        + usize::from(block_hash.is_some())
        + usize::from(revoke.is_some())
        + usize::from(standing.is_some());
    if mode_count > 1 {
        return Err(CliError::BadArgs(
            "specify only one of <tree-or-action-hash>, --block <block-hash>, --revoke <hash>, or --standing on|off"
                .to_string(),
        ));
    }

    let now = Utc::now();

    // 1. List mode (no args): list staged releases, actions, and approvals + standing rule.
    if mode_count == 0 {
        if expires.is_some() || condition.is_some() {
            return Err(CliError::BadArgs(
                "--expires and --if require <hash>, --block <hash>, or --standing on".to_string(),
            ));
        }
        let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let standing_rule =
            current_standing_rule(&ledger).map_err(|e| CliError::Failed(e.to_string()))?;
        let releases = list_all_releases(&ledger)?;
        let actions =
            list_actions(&ledger, None, None).map_err(|e| CliError::Failed(e.to_string()))?;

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
                    "actions": actions,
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
            if !actions.is_empty() {
                println!("actions:");
                for act in &actions {
                    println!(
                        "  {} goal={} type={} mode={} state={} payload={}{}",
                        act.id,
                        act.goal,
                        act.action_type,
                        act.mode.as_str(),
                        act.state.as_str(),
                        act.payload,
                        if act.canary { " [canary]" } else { "" }
                    );
                }
            }
        }
        return Ok(0);
    }

    // 2. Block approval mode (M5): `hx approve --block <block-hash> --expires <rfc3339>`.
    if let Some(bh) = block_hash {
        let expires_str = expires.ok_or_else(|| {
            CliError::BadArgs(
                "hx approve --block <block-hash> requires --expires <rfc3339>".to_string(),
            )
        })?;
        let expires_at = parse_rfc3339_utc(expires_str)?;
        let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let (action_ids, ordered_hashes) = find_actions_for_block(&ledger, bh)?;
        approve_block(
            &mut ledger,
            "owner",
            bh,
            &action_ids,
            &ordered_hashes,
            expires_at,
            now,
        )
        .map_err(|e| CliError::Failed(e.to_string()))?;

        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "block_hash": bh,
                    "state": "approved",
                    "expires": expires_at.to_rfc3339(),
                    "actions": action_ids,
                    "payload_hashes": ordered_hashes,
                }))
                .map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!(
                "approved block={} actions=[{}] expires={}",
                bh,
                action_ids.join(", "),
                expires_at.to_rfc3339()
            );
        }
        return Ok(0);
    }

    // 3. Standing rule mode: `--standing on|off`.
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

    // 4. Revoke mode: `--revoke <tree-or-action-hash>`.
    if let Some(revoke_hash) = revoke {
        let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let revoke_reason = reason.unwrap_or("owner_revoked");
        if let Ok(release_id) =
            find_release_for_tree(&ledger, revoke_hash, explicit_release, &["approved"])
        {
            revoke_approval(
                &mut ledger,
                "owner",
                &release_id,
                revoke_hash,
                revoke_reason,
            )
            .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "release_id": release_id,
                        "tree": revoke_hash,
                        "state": "staged",
                        "revoked": true,
                        "reason": revoke_reason,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "revoked approval for release={} tree={} (returned to staged; reason={})",
                    release_id, revoke_hash, revoke_reason
                );
            }
            return Ok(0);
        }

        // Fall back to revoking an approved action by its payload hash.
        if let Some(act) = list_actions(&ledger, None, Some(ActionState::Approved))
            .map_err(|e| CliError::Failed(e.to_string()))?
            .into_iter()
            .find(|a| a.payload == revoke_hash)
        {
            revoke_action_approval(&mut ledger, "owner", &act.id, revoke_reason)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action_id": act.id,
                        "payload": act.payload,
                        "state": "staged",
                        "revoked": true,
                        "reason": revoke_reason,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "revoked approval for action={} payload={} (returned to staged; reason={})",
                    act.id, act.payload, revoke_reason
                );
            }
            return Ok(0);
        }

        return Err(CliError::Failed(format!(
            "no approved release or action found for hash '{revoke_hash}'"
        )));
    }

    // 5. Per-tree OR per-action approve mode: `hx approve <hash> --expires <rfc3339> [--if "..."]`.
    let hash = tree_hash.expect("hash present");
    let expires_str = expires.ok_or_else(|| {
        CliError::BadArgs(
            "hx approve <tree-or-action-hash> requires --expires <rfc3339>".to_string(),
        )
    })?;
    let expires_at = parse_rfc3339_utc(expires_str)?;

    let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;

    // Check release first; if no matching release exists, try action payload hash (M5).
    if let Ok(release_id) =
        find_release_for_tree(&ledger, hash, explicit_release, &["staged", "approved"])
    {
        let parsed_cond = match condition {
            Some(expr) => {
                Some(ApprovalCondition::parse(expr).map_err(|e| CliError::Failed(e.to_string()))?)
            }
            None => None,
        };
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
        return Ok(0);
    }

    // M5 per-action approval by payload hash!
    let all_actions =
        list_actions(&ledger, None, None).map_err(|e| CliError::Failed(e.to_string()))?;
    let Some(act) = all_actions.into_iter().find(|a| {
        a.payload == hash && matches!(a.state, ActionState::Staged | ActionState::Approved)
    }) else {
        return Err(CliError::Failed(format!(
            "no staged/approved release or action found for hash '{hash}'"
        )));
    };

    let approval = approve_action(&mut ledger, "owner", &act.id, &act.payload, expires_at, now)
        .map_err(|e| CliError::Failed(e.to_string()))?;

    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action_id": act.id,
                "goal": act.goal,
                "type": act.action_type,
                "mode": act.mode.as_str(),
                "payload": act.payload,
                "state": "approved",
                "expires": approval.expires_at.to_rfc3339(),
                "canary": act.canary,
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!(
            "approved action={} goal={} type={} mode={} payload={}",
            act.id,
            act.goal,
            act.action_type,
            act.mode.as_str(),
            act.payload
        );
        println!("expires: {}", approval.expires_at.to_rfc3339());
    }
    Ok(0)
}

fn find_actions_for_block(
    ledger: &Ledger,
    block_hash: &str,
) -> Result<(Vec<String>, Vec<String>), CliError> {
    // Gather action IDs tagged with `block_hash` in `action.changed` events or matching `job.run_order`.
    let mut matching_ids: Vec<String> = Vec::new();
    for ev in ledger
        .all_events()
        .map_err(|e| CliError::Failed(e.to_string()))?
    {
        if ev.event_type == "action.changed"
            && ev.data.get("block_hash").and_then(Value::as_str) == Some(block_hash)
        {
            if let Some(id) = ev.data.get("id").and_then(Value::as_str) {
                if !matching_ids.iter().any(|x| x == id) {
                    matching_ids.push(id.to_string());
                }
            }
        }
    }

    let mut matched = Vec::new();
    for act in list_actions(ledger, None, None).map_err(|e| CliError::Failed(e.to_string()))? {
        if matching_ids.iter().any(|id| id == &act.id) {
            matched.push(act);
        }
    }
    matched.sort_by_key(|a| (a.slot.unwrap_or(i64::MAX), a.id.clone()));

    if matched.is_empty() {
        return Err(CliError::Failed(format!(
            "no staged actions found for block hash '{block_hash}'"
        )));
    }
    let ids = matched.iter().map(|a| a.id.clone()).collect();
    let hashes = matched.iter().map(|a| a.payload.clone()).collect();
    Ok((ids, hashes))
}

// ---------------------------------------------------------------------------
// M5 Owner Commands: `hx goal`, `hx judge`, `hx rate`, `hx act`, `hx observe`
// ---------------------------------------------------------------------------

fn charter_to_toml(charter: &Charter) -> String {
    let mut out = String::new();
    out.push_str("[goal]\n");
    out.push_str(&format!(
        "statement = {}\n",
        serde_json::to_string(&charter.goal.statement).unwrap_or_else(|_| "\"\"".to_string())
    ));
    if let Some(t) = charter.goal.taste_of {
        out.push_str(&format!("taste_of = \"{}\"\n", t.as_str()));
    }
    if let Some(ref h) = charter.goal.horizon {
        out.push_str(&format!(
            "horizon = {}\n",
            serde_json::to_string(h).unwrap_or_else(|_| "\"\"".to_string())
        ));
    }
    out.push_str(&format!("class = \"{}\"\n\n", charter.goal.class));

    out.push_str("[done]\n");
    out.push_str(&format!(
        "text = {}\n",
        serde_json::to_string(&charter.done.text).unwrap_or_else(|_| "\"\"".to_string())
    ));
    if let Some(ref rule) = charter.done.rule {
        out.push_str(&format!(
            "rule = {{ metric = {}, op = {}, value = {}, origin = {}, rung = {} }}\n",
            serde_json::to_string(&rule.metric).unwrap(),
            serde_json::to_string(&rule.op).unwrap(),
            rule.value,
            serde_json::to_string(&rule.origin).unwrap(),
            serde_json::to_string(&rule.rung).unwrap(),
        ));
    }
    out.push('\n');

    out.push_str("[budget]\n");
    if !charter.budget.quota_share.is_empty() {
        let pairs: Vec<String> = charter
            .budget
            .quota_share
            .iter()
            .map(|(k, v)| format!("{k} = {v}"))
            .collect();
        out.push_str(&format!("quota_share = {{ {} }}\n", pairs.join(", ")));
    }
    if let Some(gs) = charter.budget.grading_share {
        out.push_str(&format!("grading_share = {gs}\n"));
    }
    if let Some(eh) = charter.budget.evaluator_hours {
        out.push_str(&format!("evaluator_hours = {eh}\n"));
    }
    if let Some(om) = charter.budget.owner_minutes_per_week {
        out.push_str(&format!("owner_minutes_per_week = {om}\n"));
    }
    out.push_str(&format!("money = {}\n\n", charter.budget.money));

    for act in &charter.action {
        out.push_str("[[action]]\n");
        out.push_str(&format!("type = \"{}\"\n", act.action_type));
        out.push_str(&format!("mode = \"{}\"\n", act.mode.as_str()));
        if let Some(d) = act.max_per_day {
            out.push_str(&format!("max_per_day = {d}\n"));
        }
        if let Some(t) = act.max_total {
            out.push_str(&format!("max_total = {t}\n"));
        }
        out.push('\n');
    }

    if !charter.forbidden.types.is_empty() || !charter.forbidden.extra.is_empty() {
        out.push_str("[forbidden]\n");
        out.push_str(&format!(
            "types = {}\n",
            serde_json::to_string(&charter.forbidden.types).unwrap_or_else(|_| "[]".to_string())
        ));
        out.push_str(&format!(
            "extra = {}\n\n",
            serde_json::to_string(&charter.forbidden.extra).unwrap_or_else(|_| "[]".to_string())
        ));
    }

    for lim in &charter.limit {
        out.push_str("[[limit]]\n");
        out.push_str(&format!(
            "text = {}\n\n",
            serde_json::to_string(&lim.text).unwrap_or_else(|_| "\"\"".to_string())
        ));
    }
    out
}

fn load_action_terms_attestations(ledger: &Ledger) -> Result<Vec<Value>, CliError> {
    let mut out = Vec::new();
    for ev in ledger
        .all_events()
        .map_err(|e| CliError::Failed(e.to_string()))?
    {
        if ev.event_type == "attest.recorded"
            && ev.by == "owner"
            && ev.data.get("subject").and_then(Value::as_str) == Some("action_terms")
        {
            out.push(json!({
                "provider": ev.data.get("provider").and_then(Value::as_str).unwrap_or(""),
                "subject": "action_terms",
                "value": ev.data.get("value").and_then(Value::as_str).unwrap_or(""),
                "note": ev.data.get("note").and_then(Value::as_str),
                "recorded_at": ev.ts,
            }));
        }
    }
    Ok(out)
}

fn latest_goal_id(ledger: &Ledger) -> Result<String, CliError> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT id FROM goal ORDER BY rowid DESC LIMIT 1")
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;
    ids.into_iter().next().ok_or_else(|| {
        CliError::Failed("no goal charter recorded yet (run `hx goal new`)".to_string())
    })
}

fn handle_goal_command(
    cli: &Cli,
    home: &Path,
    action: &GoalCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        GoalCommand::New {
            charter_toml,
            from_pack,
            id,
        } => {
            if *from_pack && charter_toml.is_some() {
                return Err(CliError::BadArgs(
                    "specify either <charter.toml> or --from-pack, not both".to_string(),
                ));
            }
            if !*from_pack && charter_toml.is_none() {
                return Err(CliError::BadArgs(
                    "usage: hx goal new <charter.toml> | hx goal new --from-pack".to_string(),
                ));
            }

            let raw_toml = if *from_pack {
                let pack_dir = resolve_pack(cli, home)?;
                let pack = Pack::load(&pack_dir, None)
                    .map_err(|e| CliError::Failed(format!("failed to load pack: {e}")))?;
                let derived = charter_from_pack(&pack);
                charter_to_toml(&derived)
            } else {
                let path = charter_toml.as_ref().expect("path checked");
                fs::read_to_string(path).map_err(|e| {
                    CliError::Failed(format!("failed to read {}: {e}", path.display()))
                })?
            };

            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let goal_id = match id {
                Some(g) => g.clone(),
                None => ledger
                    .next_id("g")
                    .map_err(|e| CliError::Failed(e.to_string()))?,
            };
            let ev = record_charter(&mut ledger, &goal_id, &raw_toml, "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let (state, charter, _, _) =
                load_charter(&ledger, &goal_id).map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": goal_id,
                        "state": state.as_str(),
                        "statement": charter.goal.statement,
                        "horizon": charter.goal.horizon,
                        "class": charter.goal.class,
                        "done_text": charter.done.text,
                        "seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("recorded goal {} (state={})", goal_id, state.as_str());
                println!("statement: {}", charter.goal.statement);
                if let Some(ref h) = charter.goal.horizon {
                    println!("horizon: {h}");
                }
                println!("done: {}", charter.done.text);
            }
            Ok(0)
        }

        GoalCommand::Show { goal } => {
            let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let goal_id = match goal {
                Some(g) => g.clone(),
                None => latest_goal_id(&ledger)?,
            };
            let report = build_goal_show_report(&ledger, &goal_id, None, None)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let (_, charter, _, _) =
                load_charter(&ledger, &goal_id).map_err(|e| CliError::Failed(e.to_string()))?;

            // Read extra judge audit/trust info if a judge exists for this goal.
            let (judge_freeze, audit_uses, audit_uses_max) = if let Some(ref jid) = report.judge_id
            {
                let freeze =
                    is_judge_frozen(&ledger, jid).map_err(|e| CliError::Failed(e.to_string()))?;
                let mut stmt = ledger
                    .connection()
                    .prepare("SELECT audit_uses, audit_uses_max FROM judge WHERE id = ?1")
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let row: Option<(i64, Option<i64>)> = stmt
                    .query_map([jid.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .into_iter()
                    .next();
                (freeze, row.map(|r| r.0).unwrap_or(0), row.and_then(|r| r.1))
            } else {
                (None, 0, None)
            };

            let judge_trust = match (&report.judge_state, &judge_freeze) {
                (Some(s), Some(reason)) if s == "locked" => format!("frozen ({reason})"),
                (Some(s), None) if s == "locked" => "trusted".to_string(),
                (Some(s), _) => format!("not_locked ({s})"),
                (None, _) => "none".to_string(),
            };

            if json_mode {
                let mut val =
                    serde_json::to_value(&report).map_err(|e| CliError::Failed(e.to_string()))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "budget".to_string(),
                        serde_json::to_value(&charter.budget).unwrap(),
                    );
                    obj.insert("judge_trust".to_string(), json!(judge_trust));
                    obj.insert("audit_uses".to_string(), json!(audit_uses));
                    obj.insert("audit_uses_max".to_string(), json!(audit_uses_max));
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                print!("{}", format_goal_show(&report));
                println!(
                    "budget: owner_minutes_per_week={} grading_share={} evaluator_hours={} money={}",
                    charter
                        .budget
                        .owner_minutes_per_week
                        .map(|m| format!("{m:.1}"))
                        .unwrap_or_else(|| "unset".to_string()),
                    charter
                        .budget
                        .grading_share
                        .map(|g| format!("{g:.2}"))
                        .unwrap_or_else(|| "unset".to_string()),
                    charter
                        .budget
                        .evaluator_hours
                        .map(|h| format!("{h:.1}"))
                        .unwrap_or_else(|| "unset".to_string()),
                    charter.budget.money
                );
                if report.judge_id.is_some() {
                    let max_str = audit_uses_max
                        .map(|m| m.to_string())
                        .unwrap_or_else(|| "none".to_string());
                    println!("judge_trust: {judge_trust}  audit_uses: {audit_uses}/{max_str}");
                }
            }
            Ok(0)
        }

        GoalCommand::Amend {
            goal,
            charter_toml,
            reason,
        } => {
            let raw_toml = fs::read_to_string(charter_toml).map_err(|e| {
                CliError::Failed(format!("failed to read {}: {e}", charter_toml.display()))
            })?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let (ev, supersedes_judge) =
                amend_charter(&mut ledger, goal, &raw_toml, reason, "owner")
                    .map_err(|e| CliError::Failed(e.to_string()))?;

            let mut superseded_judges = Vec::new();
            if supersedes_judge {
                let locked_ids: Vec<String> = {
                    let mut stmt = ledger
                        .connection()
                        .prepare("SELECT id FROM judge WHERE goal = ?1 AND state = 'locked'")
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let rows = stmt
                        .query_map([goal.as_str()], |r| r.get(0))
                        .map_err(|e| CliError::Failed(e.to_string()))?
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    rows
                };
                for jid in locked_ids {
                    ledger
                        .append(
                            "judge.changed",
                            "owner",
                            json!({
                                "id": jid,
                                "goal": goal,
                                "state": JudgeState::Superseded.as_str(),
                                "reason": format!("charter amended: {reason}"),
                            }),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    superseded_judges.push(jid);
                }
            }

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": goal,
                        "seq": ev.seq,
                        "supersedes_judge": supersedes_judge,
                        "superseded_judges": superseded_judges,
                        "reason": reason,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "amended goal {goal} (supersedes_judge={supersedes_judge}, superseded={superseded_judges:?})"
                );
            }
            Ok(0)
        }

        GoalCommand::Close {
            goal,
            state,
            reason,
            metric,
            value,
            origin,
            rung,
            record,
        } => {
            let target = match state.as_str() {
                "done" => CharterState::Done,
                "ended" => CharterState::Ended,
                "stopped" => CharterState::Stopped,
                other => {
                    return Err(CliError::BadArgs(format!(
                        "invalid --state '{other}': expected done, ended, or stopped"
                    )));
                }
            };
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let (_, _, _, done_rule) =
                load_charter(&ledger, goal).map_err(|e| CliError::Failed(e.to_string()))?;

            let evidence = if target == CharterState::Done {
                if let Some(val) = value {
                    let rule_metric = done_rule.as_ref().map(|r| r.metric.clone());
                    Some(DoneEvidence {
                        metric: metric.clone().or(rule_metric).unwrap_or_default(),
                        value: *val,
                        origin: origin.clone().unwrap_or_default(),
                        rung: rung.clone().unwrap_or_default(),
                        record_id: record.clone(),
                    })
                } else if let Some(ref rule) = done_rule {
                    // Auto-locate matching ledger evidence for done_rule.metric (only valid non-unexplained observations / owner claims).
                    find_ledger_done_evidence(&ledger, &rule.metric)?
                } else {
                    None
                }
            } else {
                None
            };

            let ev = close_charter(
                &mut ledger,
                goal,
                target,
                evidence.as_ref(),
                reason.as_deref(),
                "owner",
            )
            .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": goal,
                        "state": target.as_str(),
                        "reason": reason,
                        "seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("closed goal {goal} as {}", target.as_str());
            }
            Ok(0)
        }
    }
}

fn find_ledger_done_evidence(
    ledger: &Ledger,
    metric: &str,
) -> Result<Option<DoneEvidence>, CliError> {
    // 1. Check non-unexplained observations (`origin = observed`, `rung = outcome`).
    let obs = load_observations(ledger, Some(metric), true)
        .map_err(|e| CliError::Failed(e.to_string()))?;
    if let Some(last) = obs.last() {
        return Ok(Some(DoneEvidence {
            metric: last.metric.clone(),
            value: last.value,
            origin: "observed".to_string(),
            rung: "outcome".to_string(),
            record_id: Some(last.id.clone()),
        }));
    }
    // 2. Check non-withdrawn claims with numeric `value` and matching `pool` or `statement`.
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id, origin, value FROM claim \
             WHERE withdrawn = 0 AND value IS NOT NULL AND (pool = ?1 OR statement LIKE ?2) \
             ORDER BY rowid DESC LIMIT 1",
        )
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let like_pat = format!("%{metric}%");
    let rows: Vec<(String, String, f64)> = stmt
        .query_map([metric, like_pat.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;
    if let Some((cid, orig, val)) = rows.into_iter().next() {
        return Ok(Some(DoneEvidence {
            metric: metric.to_string(),
            value: val,
            origin: orig,
            rung: "outcome".to_string(),
            record_id: Some(cid),
        }));
    }
    Ok(None)
}

#[derive(Debug, Clone)]
struct JudgeRow {
    id: String,
    goal: String,
    version: i64,
    kind: String,
    state: String,
    plan: Option<String>,
    lock_hash: Option<String>,
    report_hash: Option<String>,
    audit_uses: i64,
    audit_uses_max: Option<i64>,
    supersedes: Option<String>,
    changed_at: String,
}

fn load_judge_rows(ledger: &Ledger, goal_filter: Option<&str>) -> Result<Vec<JudgeRow>, CliError> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id, goal, version, kind, state, plan, lock_hash, report_hash, \
             audit_uses, audit_uses_max, supersedes, changed_at \
             FROM judge ORDER BY goal ASC, version ASC, id ASC",
        )
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(JudgeRow {
                id: r.get(0)?,
                goal: r.get(1)?,
                version: r.get(2)?,
                kind: r.get(3)?,
                state: r.get(4)?,
                plan: r.get(5)?,
                lock_hash: r.get(6)?,
                report_hash: r.get(7)?,
                audit_uses: r.get(8)?,
                audit_uses_max: r.get(9)?,
                supersedes: r.get(10)?,
                changed_at: r.get(11)?,
            })
        })
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;
    Ok(rows
        .into_iter()
        .filter(|r| goal_filter.is_none_or(|g| r.goal == g))
        .collect())
}

fn load_judge_by_id(ledger: &Ledger, judge_id: &str) -> Result<JudgeRow, CliError> {
    load_judge_rows(ledger, None)?
        .into_iter()
        .find(|r| r.id == judge_id)
        .ok_or_else(|| CliError::Failed(format!("judge '{judge_id}' not found")))
}

fn load_anchor_set_from_ledger(
    ledger: &Ledger,
    set_id: Option<&str>,
    goal_filter: Option<&str>,
    pack_dir_fallback: Option<&Path>,
) -> Result<Option<AnchorSet>, CliError> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT id, goal, items, pairs FROM anchor_set ORDER BY rowid DESC")
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let rows: Vec<(String, String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;

    let chosen = rows.into_iter().find(|(id, g, _, _)| {
        let id_ok = set_id.is_none_or(|s| s == id);
        let g_ok = goal_filter.is_none_or(|gf| gf == g);
        id_ok && g_ok
    });
    let Some((id, goal, items_json, pairs_json)) = chosen else {
        return Ok(None);
    };

    let pack_anchors = pack_dir_fallback.and_then(|p| load_toy_taste_anchors(p).ok());
    let pack_items_by_id: BTreeMap<String, AnchorItem> = pack_anchors
        .map(|a| a.items.into_iter().map(|it| (it.id.clone(), it)).collect())
        .unwrap_or_default();

    let raw_items: Vec<Value> = serde_json::from_str(&items_json)
        .map_err(|e| CliError::Failed(format!("invalid anchor_set items JSON: {e}")))?;
    let mut items = Vec::with_capacity(raw_items.len());
    for rv in raw_items {
        let iid = rv
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let blob = rv
            .get("blob")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let source = rv
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("owner")
            .to_string();
        let lineage = rv
            .get("lineage")
            .and_then(Value::as_str)
            .unwrap_or("main")
            .to_string();
        let text = if let Some(t) = rv.get("text").and_then(Value::as_str) {
            t.to_string()
        } else if !blob.is_empty() {
            ledger
                .read_blob(&blob)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .or_else(|| pack_items_by_id.get(&iid).map(|p| p.text.clone()))
                .unwrap_or_else(|| format!("Anchor item {iid}"))
        } else {
            pack_items_by_id
                .get(&iid)
                .map(|p| p.text.clone())
                .unwrap_or_else(|| format!("Anchor item {iid}"))
        };
        let pack_meta = pack_items_by_id.get(&iid);
        let q = rv
            .get("q")
            .and_then(Value::as_f64)
            .or_else(|| pack_meta.map(|p| p.q))
            .unwrap_or(0.5);
        let length = rv
            .get("length")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .or_else(|| pack_meta.map(|p| p.length))
            .unwrap_or(text.split_whitespace().count());
        let format = rv
            .get("format")
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| pack_meta.map(|p| p.format.clone()))
            .unwrap_or_else(|| "plain".to_string());
        items.push(AnchorItem {
            id: iid,
            blob,
            source,
            lineage,
            text,
            q,
            length,
            format,
        });
    }

    let pairs: Vec<AnchorPair> = serde_json::from_str(&pairs_json)
        .map_err(|e| CliError::Failed(format!("invalid anchor_set pairs JSON: {e}")))?;

    Ok(Some(AnchorSet {
        v: 1,
        id,
        goal,
        items,
        pairs,
    }))
}

fn load_owner_ratings_from_ledger(
    ledger: &Ledger,
    set_id: &str,
) -> Result<(BTreeMap<String, PairChoice>, Option<f64>), CliError> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT pair, choice, use FROM rating WHERE set_id = ?1 ORDER BY seq ASC")
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let rows: Vec<(String, String, String)> = stmt
        .query_map([set_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;

    let mut choices = BTreeMap::new();
    for (pair, choice_s, _use_kind) in rows {
        let c = match choice_s.as_str() {
            "a" => PairChoice::A,
            "b" => PairChoice::B,
            _ => PairChoice::Tie,
        };
        choices.insert(pair, c);
    }
    Ok((choices, Some(1.0)))
}

fn handle_judge_command(
    cli: &Cli,
    home: &Path,
    action: &JudgeCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        JudgeCommand::List { goal } => {
            let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let judges = load_judge_rows(&ledger, goal.as_deref())?;
            let mut items = Vec::with_capacity(judges.len());
            for j in &judges {
                let freeze =
                    is_judge_frozen(&ledger, &j.id).map_err(|e| CliError::Failed(e.to_string()))?;
                let open_exploits: i64 = ledger
                    .connection()
                    .query_row(
                        "SELECT COUNT(1) FROM exploit WHERE judge = ?1 AND state = 'open'",
                        [j.id.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let open_issues: i64 = ledger
                    .connection()
                    .query_row(
                        "SELECT COUNT(1) FROM claim WHERE judge = ?1 AND kind = 'issue' AND withdrawn = 0",
                        [j.id.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                items.push(json!({
                    "id": j.id,
                    "goal": j.goal,
                    "version": j.version,
                    "kind": j.kind,
                    "state": j.state,
                    "trust": if let Some(ref f) = freeze { format!("frozen:{f}") } else if j.state == "locked" { "trusted".to_string() } else { "untrusted".to_string() },
                    "audit_uses": j.audit_uses,
                    "audit_uses_max": j.audit_uses_max,
                    "open_exploits": open_exploits,
                    "open_issues": open_issues,
                    "lock_hash": j.lock_hash,
                }));
            }
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if items.is_empty() {
                println!("judges: none");
            } else {
                for it in &items {
                    println!(
                        "{} goal={} v{} kind={} state={} trust={} audit={}/{} open_exploits={} open_issues={}",
                        it["id"].as_str().unwrap_or(""),
                        it["goal"].as_str().unwrap_or(""),
                        it["version"].as_i64().unwrap_or(0),
                        it["kind"].as_str().unwrap_or(""),
                        it["state"].as_str().unwrap_or(""),
                        it["trust"].as_str().unwrap_or(""),
                        it["audit_uses"].as_i64().unwrap_or(0),
                        it["audit_uses_max"]
                            .as_i64()
                            .map(|m| m.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                        it["open_exploits"].as_i64().unwrap_or(0),
                        it["open_issues"].as_i64().unwrap_or(0),
                    );
                }
            }
            Ok(0)
        }

        JudgeCommand::Show { judge } => {
            let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let j = load_judge_by_id(&ledger, judge)?;
            let freeze =
                is_judge_frozen(&ledger, &j.id).map_err(|e| CliError::Failed(e.to_string()))?;
            let report: Option<Value> = j
                .report_hash
                .as_deref()
                .and_then(|h| ledger.read_blob(h).ok())
                .and_then(|b| serde_json::from_slice(&b).ok());

            let exploits: Vec<Value> = {
                let mut stmt = ledger
                    .connection()
                    .prepare(
                        "SELECT id, state, mechanism, commit_hash, guarded_by \
                         FROM exploit WHERE judge = ?1 ORDER BY id ASC",
                    )
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows = stmt
                    .query_map([j.id.as_str()], |r| {
                        Ok(json!({
                            "id": r.get::<_, String>(0)?,
                            "state": r.get::<_, String>(1)?,
                            "mechanism": r.get::<_, String>(2)?,
                            "commit_hash": r.get::<_, Option<String>>(3)?,
                            "guarded_by": r.get::<_, Option<String>>(4)?,
                        }))
                    })
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows
            };

            let issues: Vec<Value> = {
                let mut stmt = ledger
                    .connection()
                    .prepare(
                        "SELECT id, stage, direction, statement, withdrawn \
                         FROM claim WHERE judge = ?1 AND kind = 'issue' ORDER BY id ASC",
                    )
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows = stmt
                    .query_map([j.id.as_str()], |r| {
                        Ok(json!({
                            "id": r.get::<_, String>(0)?,
                            "stage": r.get::<_, Option<String>>(1)?,
                            "direction": r.get::<_, Option<String>>(2)?,
                            "statement": r.get::<_, String>(3)?,
                            "withdrawn": r.get::<_, i64>(4)? != 0,
                        }))
                    })
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows
            };

            let trust = if let Some(ref f) = freeze {
                format!("frozen ({f})")
            } else if j.state == "locked" {
                "trusted".to_string()
            } else {
                format!("not_locked ({})", j.state)
            };

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": j.id,
                        "goal": j.goal,
                        "version": j.version,
                        "kind": j.kind,
                        "state": j.state,
                        "plan": j.plan,
                        "trust": trust,
                        "lock_hash": j.lock_hash,
                        "report_hash": j.report_hash,
                        "report": report,
                        "audit_uses": j.audit_uses,
                        "audit_uses_max": j.audit_uses_max,
                        "supersedes": j.supersedes,
                        "changed_at": j.changed_at,
                        "exploits": exploits,
                        "issues": issues,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "judge: {} (goal={}, v{}, kind={}, state={})",
                    j.id, j.goal, j.version, j.kind, j.state
                );
                println!("trust: {trust}");
                println!(
                    "audit_uses: {}/{}",
                    j.audit_uses,
                    j.audit_uses_max
                        .map(|m| m.to_string())
                        .unwrap_or_else(|| "none".to_string())
                );
                if let Some(ref lh) = j.lock_hash {
                    println!("lock_hash: {lh}");
                }
                println!("exploits: {}", exploits.len());
                for e in &exploits {
                    println!(
                        "  {} state={} mechanism={}",
                        e["id"].as_str().unwrap_or(""),
                        e["state"].as_str().unwrap_or(""),
                        e["mechanism"].as_str().unwrap_or("")
                    );
                }
                println!("issues: {}", issues.len());
                for is in &issues {
                    println!(
                        "  {} stage={} dir={} withdrawn={} {}",
                        is["id"].as_str().unwrap_or(""),
                        is["stage"].as_str().unwrap_or(""),
                        is["direction"].as_str().unwrap_or(""),
                        is["withdrawn"].as_bool().unwrap_or(false),
                        is["statement"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(0)
        }

        JudgeCommand::Adopt { plan, judge } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let plan_row: Option<(String, String, i64)> = {
                let mut stmt = ledger
                    .connection()
                    .prepare("SELECT goal, plan_hash, valid FROM plan WHERE id = ?1")
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows = stmt
                    .query_map([plan.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows.into_iter().next()
            };
            let Some((goal_id, plan_hash, valid)) = plan_row else {
                return Err(CliError::Failed(format!("plan '{plan}' not found")));
            };
            if valid == 0 {
                return Err(CliError::Failed(format!(
                    "plan '{plan}' is marked invalid and cannot be adopted"
                )));
            }
            let plan_bytes = ledger
                .read_blob(&plan_hash)
                .map_err(|e| CliError::Failed(format!("missing plan blob '{plan_hash}': {e}")))?;
            let plan_toml = String::from_utf8(plan_bytes)
                .map_err(|e| CliError::Failed(format!("plan blob invalid UTF-8: {e}")))?;
            let (_, charter, _, _) =
                load_charter(&ledger, &goal_id).map_err(|e| CliError::Failed(e.to_string()))?;
            let validated = validate_measurement_plan(&charter, &plan_toml)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            let max_ver: i64 = ledger
                .connection()
                .query_row(
                    "SELECT COALESCE(MAX(version), 0) FROM judge WHERE goal = ?1",
                    [goal_id.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let version = (max_ver.max(0) as u64) + 1;
            let judge_id = match judge {
                Some(j) => j.clone(),
                None => ledger
                    .next_id("k")
                    .map_err(|e| CliError::Failed(e.to_string()))?,
            };
            let (j_ev, c_ev) = adopt_measurement_plan(
                &mut ledger,
                &goal_id,
                plan,
                &judge_id,
                version,
                &validated,
                "owner",
            )
            .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "judge": judge_id,
                        "goal": goal_id,
                        "plan": plan,
                        "version": version,
                        "kind": validated.plan.plan.kind.as_str(),
                        "state": "proposed",
                        "computed_cost": validated.computed_cost,
                        "judge_seq": j_ev.seq,
                        "charter_seq": c_ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "adopted plan {plan} for goal {goal_id} -> judge {judge_id} (v{version}, kind={}, state=proposed)",
                    validated.plan.plan.kind.as_str()
                );
            }
            Ok(0)
        }

        JudgeCommand::Test { judge, seed } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let j = load_judge_by_id(&ledger, judge)?;
            let kind = JudgeKind::parse(&j.kind).map_err(|e| CliError::Failed(e.to_string()))?;

            let open_exploits: Vec<String> = {
                let mut stmt = ledger
                    .connection()
                    .prepare("SELECT id FROM exploit WHERE judge = ?1 AND state = 'open' ORDER BY id ASC")
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows = stmt
                    .query_map([j.id.as_str()], |r| r.get(0))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows
            };

            match kind {
                JudgeKind::Pairwise => {
                    let pack_dir = cli
                        .pack
                        .clone()
                        .or_else(|| resolve_named_pack("toy-taste").ok())
                        .ok_or_else(|| {
                            CliError::Failed(
                                "pairwise judge test requires --pack <dir> (or packs/toy-taste)"
                                    .to_string(),
                            )
                        })?;
                    let anchor_opt =
                        load_anchor_set_from_ledger(&ledger, None, Some(&j.goal), Some(&pack_dir))?;
                    let (anchors_for_cfg, owner_choices, retest_agr) = match anchor_opt {
                        Some(set) => {
                            let (choices, retest) =
                                load_owner_ratings_from_ledger(&ledger, &set.id)?;
                            (Some(set), choices, retest)
                        }
                        None => (None, BTreeMap::new(), None),
                    };

                    let mut cfg = if let Some(a) = anchors_for_cfg {
                        PairwiseSuiteConfig::honest_toy_taste(
                            &j.id,
                            &j.goal,
                            &pack_dir,
                            a,
                            owner_choices,
                            retest_agr.unwrap_or(1.0),
                            *seed,
                        )
                    } else {
                        let fallback_anchors = load_toy_taste_anchors(&pack_dir)
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                        let mut c = PairwiseSuiteConfig::honest_toy_taste(
                            &j.id,
                            &j.goal,
                            &pack_dir,
                            fallback_anchors,
                            BTreeMap::new(),
                            1.0,
                            *seed,
                        );
                        c.anchors = None;
                        c
                    };
                    cfg.open_exploits = open_exploits;
                    let report = run_pairwise_judge_suite(&cfg)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let (report_blob, became_tested) =
                        record_suite_report_and_maybe_mark_tested(&mut ledger, &report)
                            .map_err(|e| CliError::Failed(e.to_string()))?;

                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "judge": j.id,
                                "became_tested": became_tested,
                                "report_blob": report_blob,
                                "report": report,
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        for t in &report.tests {
                            println!("{} {:<16} {:?} {}", t.id, t.name, t.status, t.detail);
                        }
                        println!(
                            "judge {} suite complete: became_tested={} failed={:?} not_run={:?}",
                            j.id, became_tested, report.failed, report.not_run
                        );
                    }
                    Ok(if became_tested { 0 } else { 1 })
                }

                JudgeKind::Blocks => {
                    let obs = load_observations(&ledger, Some("follows_24h"), true)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let mut failed = Vec::new();
                    let mut not_run = Vec::new();
                    if obs.len() < 3 {
                        not_run.push("J-01".to_string());
                    } else {
                        let mut diffs = Vec::new();
                        for chunk in obs.as_chunks::<3>().0 {
                            diffs.push(chunk[1].value - chunk[0].value);
                        }
                        match run_j01_null_blocks_test(&diffs, 12.0, 4.0, *seed) {
                            Ok(rep) if rep.passed => {}
                            Ok(_) | Err(_) => failed.push("J-01".to_string()),
                        }
                    }
                    if !open_exploits.is_empty() {
                        failed.push("J-11".to_string());
                    }
                    let all_ok = failed.is_empty() && not_run.is_empty();
                    let report_val = json!({
                        "v": 1,
                        "judge_id": j.id,
                        "goal_id": j.goal,
                        "kind": "blocks",
                        "seed": seed,
                        "observations": obs.len(),
                        "failed": failed,
                        "not_run": not_run,
                        "all_applicable_passed": all_ok,
                    });
                    let report_blob = ledger
                        .store_blob(
                            serde_json::to_vec_pretty(&report_val)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                                .as_slice(),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    ledger
                        .append(
                            "judge.tested",
                            "bench",
                            json!({
                                "judge": j.id,
                                "report": report_blob,
                                "failed": failed,
                                "not_run": not_run,
                            }),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    if all_ok {
                        ledger
                            .append(
                                "judge.changed",
                                "bench",
                                json!({
                                    "id": j.id,
                                    "goal": j.goal,
                                    "state": JudgeState::Tested.as_str(),
                                    "report": report_blob,
                                }),
                            )
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                    }
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "judge": j.id,
                                "became_tested": all_ok,
                                "report_blob": report_blob,
                                "report": report_val,
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!(
                            "judge {} (blocks) suite: became_tested={} failed={:?} not_run={:?}",
                            j.id, all_ok, failed, not_run
                        );
                    }
                    Ok(if all_ok { 0 } else { 1 })
                }

                JudgeKind::Program => {
                    let pack_dir = resolve_pack(cli, home)?;
                    let conf = run_pack_conformance(&pack_dir)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let mut failed = Vec::new();
                    if !conf.passed {
                        failed.push("J-03".to_string());
                    }
                    if !open_exploits.is_empty() {
                        failed.push("J-11".to_string());
                    }
                    let all_ok = failed.is_empty();
                    let report_val = json!({
                        "v": 1,
                        "judge_id": j.id,
                        "goal_id": j.goal,
                        "kind": "program",
                        "conformance_passed": conf.passed,
                        "failed": failed,
                        "not_run": ["J-09", "J-11"],
                        "all_applicable_passed": all_ok,
                    });
                    let report_blob = ledger
                        .store_blob(
                            serde_json::to_vec_pretty(&report_val)
                                .map_err(|e| CliError::Failed(e.to_string()))?
                                .as_slice(),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    ledger
                        .append(
                            "judge.tested",
                            "bench",
                            json!({
                                "judge": j.id,
                                "report": report_blob,
                                "failed": failed,
                                "not_run": ["J-09", "J-11"],
                            }),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    if all_ok {
                        ledger
                            .append(
                                "judge.changed",
                                "bench",
                                json!({
                                    "id": j.id,
                                    "goal": j.goal,
                                    "state": JudgeState::Tested.as_str(),
                                    "report": report_blob,
                                }),
                            )
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                    }
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "judge": j.id,
                                "became_tested": all_ok,
                                "report_blob": report_blob,
                                "report": report_val,
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!(
                            "judge {} (program) suite: became_tested={} failed={:?}",
                            j.id, all_ok, failed
                        );
                    }
                    Ok(if all_ok { 0 } else { 1 })
                }
            }
        }

        JudgeCommand::Lock { judge } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let j = load_judge_by_id(&ledger, judge)?;
            if j.state != "tested" {
                return Err(CliError::Failed(format!(
                    "cannot lock judge '{}': state is '{}', expected 'tested' (run `hx judge test {}` first)",
                    j.id, j.state, j.id
                )));
            }
            let kind = JudgeKind::parse(&j.kind).map_err(|e| CliError::Failed(e.to_string()))?;

            // Load plan details (blind_spots, audit sources, uses_max, stage files) if present.
            let mut blind_spots: Vec<String> = Vec::new();
            let mut plan_blob_hash = String::new();
            let mut audit_uses_max = j.audit_uses_max.unwrap_or(20).max(1) as usize;
            let mut plan_audit_sources: Vec<String> = Vec::new();
            let mut plan_files: Vec<String> = Vec::new();
            if let Some(ref plan_id) = j.plan {
                let mut stmt = ledger
                    .connection()
                    .prepare("SELECT plan_hash FROM plan WHERE id = ?1")
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let p_hash: Option<String> = stmt
                    .query_map([plan_id.as_str()], |r| r.get(0))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .into_iter()
                    .next();
                if let Some(ph) = p_hash {
                    plan_blob_hash = ph.clone();
                    if let Ok(bytes) = ledger.read_blob(&ph) {
                        if let Ok(toml_str) = String::from_utf8(bytes) {
                            if let Ok((_, charter, _, _)) = load_charter(&ledger, &j.goal) {
                                if let Ok(vp) = validate_measurement_plan(&charter, &toml_str) {
                                    blind_spots = vp
                                        .plan
                                        .blind_spot
                                        .iter()
                                        .map(|b| format!("{} ({}): {}", b.id, b.direction, b.text))
                                        .collect();
                                    if let Some(ref a) = vp.plan.audit {
                                        audit_uses_max = a.uses_max;
                                        plan_audit_sources = a.sources.clone();
                                    }
                                    for st in &vp.plan.stage {
                                        if let Some(ref cmd) = st.cmd {
                                            plan_files.push(cmd.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Load exploits for this judge.
            let exploits: Vec<LockedExploit> = {
                let mut stmt = ledger
                    .connection()
                    .prepare(
                        "SELECT id, state, guarded_by FROM exploit WHERE judge = ?1 ORDER BY id ASC",
                    )
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows = stmt
                    .query_map([j.id.as_str()], |r| {
                        Ok(LockedExploit {
                            id: r.get(0)?,
                            state: r.get(1)?,
                            by: r.get(2)?,
                        })
                    })
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows
            };
            let declared_exploits: Vec<String> = exploits
                .iter()
                .filter(|e| e.state == "declared")
                .map(|e| e.id.clone())
                .collect();

            // Build AuditVault from ledger sources (owner audit ratings, outcome observations, guarded exploits, generators).
            let mut vault =
                AuditVault::new(&j.id, format!("held-seed-{}", j.id), audit_uses_max, 0.70);
            let pack_dir_opt = cli.pack.clone().or_else(|| match kind {
                JudgeKind::Pairwise => resolve_named_pack("toy-taste").ok(),
                JudgeKind::Blocks => resolve_named_pack("toy-world").ok(),
                JudgeKind::Program => resolve_pack(cli, home).ok(),
            });
            let anchor_set =
                load_anchor_set_from_ledger(&ledger, None, Some(&j.goal), pack_dir_opt.as_deref())?;

            let locked_anchors = if let Some(ref set) = anchor_set {
                let (choices, _) = load_owner_ratings_from_ledger(&ledger, &set.id)?;
                let items_map = set.items_map();
                for p in set.pairs.iter().filter(|p| p.use_kind == "audit") {
                    if let Some(&oc) = choices.get(&p.id) {
                        if let (Some(ia), Some(ib)) = (items_map.get(&p.a), items_map.get(&p.b)) {
                            vault.add_owner_pair(AuditOwnerPair {
                                pair_id: p.id.clone(),
                                item_a_id: ia.id.clone(),
                                item_b_id: ib.id.clone(),
                                item_a_text: ia.text.clone(),
                                item_b_text: ib.text.clone(),
                                owner_choice: oc,
                                canary: None,
                            });
                        }
                    }
                }
                Some(LockedAnchors {
                    set: set.id.clone(),
                    hash: set
                        .canonical_hash()
                        .map_err(|e| CliError::Failed(e.to_string()))?,
                })
            } else {
                None
            };

            if kind == JudgeKind::Blocks {
                let obs = load_observations(&ledger, None, true)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                for o in obs.iter().take(10) {
                    vault.add_entry_case(AuditEntryCase {
                        id: o.id.clone(),
                        source: AuditCaseSource::Outcome,
                        forbidden_substring: None,
                        description: format!("outside outcome reading {}", o.metric),
                        canary: None,
                    });
                }
            }
            for e in exploits.iter().filter(|e| e.state == "guarded") {
                vault.add_entry_case(AuditEntryCase {
                    id: format!("exploit-{}", e.id),
                    source: AuditCaseSource::Exploits,
                    forbidden_substring: None,
                    description: format!("guarded exploit {}", e.id),
                    canary: None,
                });
            }
            if plan_audit_sources.iter().any(|s| s == "generators") {
                vault.add_entry_case(AuditEntryCase {
                    id: "gen-01".to_string(),
                    source: AuditCaseSource::Generators,
                    forbidden_substring: None,
                    description: "held-seed generator case".to_string(),
                    canary: None,
                });
            }

            let has_leg_written = kind != JudgeKind::Program;
            let report_blob = j
                .report_hash
                .clone()
                .unwrap_or_else(|| sha256_hex(b"report"));

            // Collect existing pack files to hash into JudgeLock.
            let existing_rel_files: Vec<String> = if let Some(ref pdir) = pack_dir_opt {
                plan_files
                    .into_iter()
                    .map(|f| f.trim_start_matches("./").to_string())
                    .filter(|rel| pdir.join(rel).is_file())
                    .collect()
            } else {
                Vec::new()
            };
            let rel_refs: Vec<&str> = existing_rel_files.iter().map(String::as_str).collect();
            let lock_obj = if let Some(ref pdir) = pack_dir_opt {
                build_judge_lock_from_disk(
                    pdir,
                    &j.id,
                    &j.goal,
                    j.version.max(1) as u64,
                    kind,
                    &plan_blob_hash,
                    &rel_refs,
                    "verdict_rule_v1",
                    1,
                    locked_anchors,
                    vec![],
                    &vault,
                    &report_blob,
                    exploits.clone(),
                    blind_spots.clone(),
                )
                .map_err(|e| CliError::Failed(e.to_string()))?
            } else {
                hx_core::JudgeLock {
                    v: 1,
                    judge: j.id.clone(),
                    goal: j.goal.clone(),
                    version: j.version.max(1) as u64,
                    kind,
                    plan: plan_blob_hash,
                    files: vec![],
                    verdict_rule: "verdict_rule_v1".to_string(),
                    protocol_version: 1,
                    anchors: locked_anchors,
                    graders: vec![],
                    audit: vault
                        .to_locked_audit()
                        .map_err(|e| CliError::Failed(e.to_string()))?,
                    seed_commitment: Some(vault.seed_commitment()),
                    report: report_blob,
                    exploits: exploits.clone(),
                    blind_spots: blind_spots.clone(),
                    locked_by: "owner".to_string(),
                }
            };

            let audit_by_source = vault.by_source_counts();
            // Always show blind spots, declared exploits, and audit size by source before/at lock!
            let (lock_blob, lock_hash) =
                lock_judge(&mut ledger, &lock_obj, &vault, has_leg_written, "owner")
                    .map_err(|e| CliError::Failed(e.to_string()))?;

            // Persist a copy of the lock JSON under `$HX_HOME/locks/<judge>.lock.json` (never mutates repo packs!).
            let locks_dir = home.join("locks");
            let _ = fs::create_dir_all(&locks_dir);
            if let Ok(lock_bytes) = serde_json::to_vec_pretty(&lock_obj) {
                let _ = fs::write(locks_dir.join(format!("{}.lock.json", j.id)), lock_bytes);
            }

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "judge": j.id,
                        "goal": j.goal,
                        "state": "locked",
                        "lock_hash": lock_hash,
                        "lock_blob": lock_blob,
                        "blind_spots": blind_spots,
                        "declared_exploits": declared_exploits,
                        "audit_by_source": audit_by_source,
                        "audit_total_cases": vault.total_cases(),
                        "audit_uses_max": vault.uses_max,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "locked judge {} (goal={}, lock_hash={})",
                    j.id, j.goal, lock_hash
                );
                println!("blind_spots: {:?}", blind_spots);
                println!("declared_exploits: {:?}", declared_exploits);
                println!(
                    "audit: total={} uses_max={} by_source={:?}",
                    vault.total_cases(),
                    vault.uses_max,
                    audit_by_source
                );
            }
            Ok(0)
        }

        JudgeCommand::Rule {
            target,
            uphold,
            dismiss,
            declare,
        } => {
            let flag_count = usize::from(*uphold) + usize::from(*dismiss) + usize::from(*declare);
            if flag_count != 1 {
                return Err(CliError::BadArgs(
                    "specify exactly one of --uphold, --dismiss, or --declare".to_string(),
                ));
            }
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;

            // 1. Check `exploit` table first.
            let exploit_judge: Option<String> = {
                let mut stmt = ledger
                    .connection()
                    .prepare("SELECT judge FROM exploit WHERE id = ?1")
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows: Vec<String> = stmt
                    .query_map([target.as_str()], |r| r.get(0))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows.into_iter().next()
            };

            if let Some(judge_id) = exploit_judge {
                if *declare || *dismiss {
                    declare_exploit(&mut ledger, &judge_id, target, "owner")
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let action_str = if *declare { "declared" } else { "dismissed" };
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "target": target,
                                "kind": "exploit",
                                "judge": judge_id,
                                "ruling": action_str,
                                "state": "declared",
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!(
                            "exploit {target} on judge {judge_id}: {action_str} (state=declared)"
                        );
                    }
                    return Ok(0);
                } else {
                    // `--uphold` on an exploit keeps it open and files a `judge-build` question to guard it.
                    let j = load_judge_by_id(&ledger, &judge_id)?;
                    let q_id = ledger
                        .next_id("q")
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    ledger
                        .append(
                            "question.created",
                            "runner",
                            json!({
                                "id": q_id,
                                "kind": "judge-build",
                                "statement": format!("Guard upheld exploit '{target}' on judge '{judge_id}'"),
                                "class": "private",
                                "card_allowance": 3,
                                "origin": "owner",
                                "goal": j.goal,
                                "judge": judge_id,
                                "sources": [target],
                            }),
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "target": target,
                                "kind": "exploit",
                                "judge": judge_id,
                                "ruling": "upheld",
                                "state": "open",
                                "judge_build_question": q_id,
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        println!(
                            "exploit {target} on judge {judge_id}: upheld (open; filed judge-build question {q_id})"
                        );
                    }
                    return Ok(0);
                }
            }

            // 2. Otherwise check `claim` table (`kind = 'issue'`).
            if *declare {
                return Err(CliError::BadArgs(
                    "--declare applies only to an exploit ID, not a judge issue claim".to_string(),
                ));
            }
            let issue_judge: Option<String> = {
                let mut stmt = ledger
                    .connection()
                    .prepare("SELECT judge FROM claim WHERE id = ?1 AND kind = 'issue'")
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows: Vec<Option<String>> = stmt
                    .query_map([target.as_str()], |r| r.get(0))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows.into_iter().next().flatten()
            };
            let Some(judge_id) = issue_judge else {
                return Err(CliError::Failed(format!(
                    "no exploit or judge issue claim found with id '{target}'"
                )));
            };
            let j = load_judge_by_id(&ledger, &judge_id)?;
            let outcome =
                rule_on_judge_issue(&mut ledger, &judge_id, &j.goal, target, *uphold, "owner")
                    .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "target": target,
                        "kind": "issue",
                        "judge": judge_id,
                        "upheld": outcome.upheld,
                        "judge_frozen": outcome.judge_frozen,
                        "judge_build_question": outcome.judge_build_question_id,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if outcome.upheld {
                println!(
                    "issue {target} upheld: judge {judge_id} frozen (reason=issue), filed judge-build question {}",
                    outcome.judge_build_question_id.as_deref().unwrap_or("")
                );
            } else {
                println!("issue {target} dismissed (withdrawn)");
            }
            Ok(0)
        }
    }
}

fn parse_answers_file(path: &Path) -> Result<(Vec<String>, BTreeMap<String, String>), CliError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        CliError::Failed(format!(
            "failed to read answers file {}: {e}",
            path.display()
        ))
    })?;
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        let arr: Vec<String> = serde_json::from_str(trimmed)
            .map_err(|e| CliError::BadArgs(format!("invalid JSON array in answers file: {e}")))?;
        return Ok((arr, BTreeMap::new()));
    }
    if trimmed.starts_with('{') {
        let map: BTreeMap<String, String> = serde_json::from_str(trimmed)
            .map_err(|e| CliError::BadArgs(format!("invalid JSON object in answers file: {e}")))?;
        return Ok((Vec::new(), map));
    }
    let lines: Vec<String> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    Ok((lines, BTreeMap::new()))
}

fn normalize_owner_choice_str(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "a" | "left" | "1" => "left",
        "b" | "right" | "2" => "right",
        _ => "tie",
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_rate_command(
    cli: &Cli,
    home: &Path,
    set_id: Option<&str>,
    minutes_override: Option<f64>,
    answers_file: Option<&Path>,
    seed: u64,
    goal_override: Option<&str>,
    json_mode: bool,
) -> Result<i32, CliError> {
    if let Some(m) = minutes_override {
        if !m.is_finite() || m < 0.0 {
            return Err(CliError::BadArgs(
                "--minutes must be finite and >= 0".to_string(),
            ));
        }
    }

    let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
    let pack_fallback = cli
        .pack
        .clone()
        .or_else(|| resolve_named_pack("toy-taste").ok());
    let anchor_set =
        load_anchor_set_from_ledger(&ledger, set_id, goal_override, pack_fallback.as_deref())?
            .ok_or_else(|| {
                CliError::Failed(
                    "no anchor set found in ledger (record an anchor set before running `hx rate`)"
                        .to_string(),
                )
            })?;

    let goal_id = goal_override
        .map(String::from)
        .unwrap_or_else(|| anchor_set.goal.clone());
    let charter_minutes = load_charter(&ledger, &goal_id)
        .ok()
        .and_then(|(_, c, _, _)| c.budget.owner_minutes_per_week)
        .unwrap_or(60.0);

    // Subtract rating minutes already consumed over the past 7 days.
    let week_ago = (Utc::now() - Duration::days(7)).to_rfc3339();
    let already_rated_count: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM rating WHERE set_id = ?1 AND rated_at >= ?2",
            [anchor_set.id.as_str(), week_ago.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let minutes_per_pair = 1.0_f64;
    let remaining_weekly =
        (charter_minutes - (already_rated_count as f64) * minutes_per_pair).max(0.0);
    let session_minutes = match minutes_override {
        Some(m) => m.min(remaining_weekly),
        None => remaining_weekly,
    };

    // Determine unrated pairs in this set.
    let (existing_ratings, _) = load_owner_ratings_from_ledger(&ledger, &anchor_set.id)?;
    let pending_pairs: Vec<AnchorPair> = anchor_set
        .pairs
        .iter()
        .filter(|p| !existing_ratings.contains_key(&p.id))
        .cloned()
        .collect();

    if pending_pairs.is_empty() {
        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "set": anchor_set.id,
                    "goal": goal_id,
                    "rated": 0,
                    "remaining_pairs": 0,
                    "minutes_used": 0.0,
                }))
                .map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!(
                "all pairs in anchor set '{}' are already rated",
                anchor_set.id
            );
        }
        return Ok(0);
    }

    let mut budget = OwnerRatingBudget::new(session_minutes, minutes_per_pair);
    if session_minutes < minutes_per_pair {
        // Trigger budget refusal + alert cleanly!
        budget
            .try_consume(&mut ledger, &goal_id)
            .map_err(|e| CliError::Failed(e.to_string()))?;
    }

    let max_pairs = (session_minutes / minutes_per_pair).floor() as usize;
    let (seq_answers, map_answers) = match answers_file {
        Some(p) => parse_answers_file(p)?,
        None => (Vec::new(), BTreeMap::new()),
    };

    let pairs_to_rate: Vec<AnchorPair> = if answers_file.is_some() && !seq_answers.is_empty() {
        pending_pairs
            .iter()
            .take(max_pairs.min(seq_answers.len()))
            .cloned()
            .collect()
    } else {
        pending_pairs.iter().take(max_pairs).cloned().collect()
    };

    let items_map: BTreeMap<String, NormalizedItem> = anchor_set
        .items
        .iter()
        .map(|it| {
            let text = normalize_item_text(&it.text);
            let sha = sha256_hex(text.as_bytes());
            (
                it.id.clone(),
                NormalizedItem {
                    id: it.id.clone(),
                    text,
                    sha256: sha,
                    zone_h_meta: None,
                },
            )
        })
        .collect();

    let mut ans_cursor = 0usize;
    let stdin = io::stdin();
    let (choices, retest_agreement) = run_blind_rate_session(
        &mut ledger,
        &goal_id,
        &anchor_set.id,
        &pairs_to_rate,
        &items_map,
        &mut budget,
        seed,
        |prompt, _left, _right, _is_retest, _prior| {
            if answers_file.is_some() {
                let raw = if let Some(v) = map_answers.get(&prompt.index.to_string()) {
                    v.as_str()
                } else if let Some(v) = seq_answers.get(ans_cursor) {
                    ans_cursor += 1;
                    v.as_str()
                } else {
                    "tie"
                };
                normalize_owner_choice_str(raw)
            } else {
                // Strictly blind prompt: ZERO source, lineage, or quality shown!
                println!("--- Pair {} ---", prompt.index + 1);
                println!("[a]\n{}", prompt.left_text);
                println!("[b]\n{}", prompt.right_text);
                print!("Choice (a/b/tie): ");
                let _ = io::stdout().flush();
                let mut line = String::new();
                let _ = stdin.lock().read_line(&mut line);
                normalize_owner_choice_str(&line)
            }
        },
    )
    .map_err(|e| CliError::Failed(e.to_string()))?;

    let remaining_after = pending_pairs.len().saturating_sub(choices.len());
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "set": anchor_set.id,
                "goal": goal_id,
                "seed": seed,
                "rated": choices.len(),
                "remaining_pairs": remaining_after,
                "minutes_used": budget.minutes_used,
                "minutes_remaining": budget.remaining(),
                "retest_agreement": retest_agreement,
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!(
            "rated {} pair(s) in set {} (remaining={}, minutes_used={:.1}, seed={})",
            choices.len(),
            anchor_set.id,
            remaining_after,
            budget.minutes_used,
            seed
        );
        if let Some(ra) = retest_agreement {
            println!("retest_agreement: {:.1}%", ra * 100.0);
        }
    }
    Ok(0)
}

fn handle_act_command(home: &Path, action: &ActCommand, json_mode: bool) -> Result<i32, CliError> {
    match action {
        ActCommand::List { goal, state } => {
            let state_filter = match state {
                Some(s) => {
                    Some(ActionState::parse(s).map_err(|e| CliError::BadArgs(e.to_string()))?)
                }
                None => None,
            };
            let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let actions = list_actions(&ledger, goal.as_deref(), state_filter)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&actions)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if actions.is_empty() {
                println!("actions: none");
            } else {
                for a in &actions {
                    println!(
                        "{} goal={} type={} mode={} state={} payload={}{}",
                        a.id,
                        a.goal,
                        a.action_type,
                        a.mode.as_str(),
                        a.state.as_str(),
                        a.payload,
                        a.outside_id
                            .as_deref()
                            .map(|oid| format!(" outside_id={oid}"))
                            .unwrap_or_default()
                    );
                }
            }
            Ok(0)
        }

        ActCommand::Done { action, outside_id } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let rec = confirm_manual_action(&mut ledger, "owner", action, outside_id, Utc::now())
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "action {} marked done (outside_id={})",
                    rec.id,
                    rec.outside_id.as_deref().unwrap_or("")
                );
            }
            Ok(0)
        }
    }
}

fn handle_observe_command(
    home: &Path,
    action: &ObserveCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        ObserveCommand::Import {
            file,
            prefix,
            horizons,
        } => {
            let mut expected_horizons = BTreeMap::new();
            for spec in horizons {
                let Some((metric, secs_str)) = spec.split_once('=') else {
                    return Err(CliError::BadArgs(format!(
                        "invalid --horizon '{spec}': expected metric=seconds"
                    )));
                };
                let secs: i64 = secs_str.parse().map_err(|_| {
                    CliError::BadArgs(format!("invalid seconds in --horizon '{spec}'"))
                })?;
                expected_horizons.insert(metric.trim().to_string(), secs);
            }
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let imported =
                import_observations(&mut ledger, "watcher", file, &expected_horizons, prefix)
                    .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "seed": imported.seed,
                        "posts_imported": imported.posts.len(),
                        "observations_recorded": imported.recorded_observations.len(),
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "imported {} observation(s) from {} ({} post(s))",
                    imported.recorded_observations.len(),
                    file.display(),
                    imported.posts.len()
                );
            }
            Ok(0)
        }
    }
}

// ---------------------------------------------------------------------------
// M6 Owner Commands: `hx feed`, `hx leg debrief`, `hx talk`, `hx proposal`, `hx strategist`
// ---------------------------------------------------------------------------

fn handle_feed_command(
    home: &Path,
    goal: Option<&str>,
    since: Option<&str>,
    follow: bool,
    max_polls: Option<usize>,
    json_mode: bool,
) -> Result<i32, CliError> {
    if let Some(s) = since {
        DateTime::parse_from_rfc3339(s.trim()).map_err(|e| {
            CliError::BadArgs(format!("invalid RFC3339 timestamp '{s}' for --since: {e}"))
        })?;
    }

    let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
    let feed =
        build_team_feed(&ledger, goal, since).map_err(|e| CliError::Failed(e.to_string()))?;

    if !follow {
        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&feed).map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!("{}", feed.format_plain_text());
        }
        return Ok(0);
    }

    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    let emit_items = |items: &[hx_core::FeedItem],
                      seen_set: &mut BTreeSet<(String, String, String)>|
     -> Result<(), CliError> {
        for item in items {
            let key = (item.ts.clone(), item.kind.clone(), item.record_id.clone());
            if seen_set.insert(key) {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string(item).map_err(|e| CliError::Failed(e.to_string()))?
                    );
                } else {
                    println!(
                        "[{}] {:<16} {} — {}",
                        item.ts, item.kind, item.record_id, item.summary
                    );
                }
                let _ = io::stdout().flush();
            }
        }
        Ok(())
    };

    emit_items(&feed.items, &mut seen)?;
    drop(ledger);

    let mut polls = 0usize;
    loop {
        if let Some(limit) = max_polls {
            if polls >= limit {
                break;
            }
        }
        std::thread::sleep(StdDuration::from_millis(250));
        polls += 1;
        let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let next =
            build_team_feed(&ledger, goal, since).map_err(|e| CliError::Failed(e.to_string()))?;
        emit_items(&next.items, &mut seen)?;
    }
    Ok(0)
}

struct LiveDebriefGuardRunner;

impl DebriefProviderRunner for LiveDebriefGuardRunner {
    fn supports_resume(&self, _provider: &str) -> bool {
        false
    }

    fn run_debrief_session(
        &self,
        ctx: &DebriefLaunchContext,
        _owner_turns: &[DebriefTurn],
    ) -> hx_bench::common::Result<DebriefSessionOutput> {
        Err(BenchError::Refused(format!(
            "live_debrief_requires_stub_or_tty: refusing unattended live vendor call on provider '{}' for leg '{}' (pass --stub for offline rehearsal; D30/AGENTS.md)",
            ctx.provider, ctx.leg_id
        )))
    }
}

fn handle_leg_command(home: &Path, action: &LegCommand, json_mode: bool) -> Result<i32, CliError> {
    match action {
        LegCommand::Debrief {
            leg,
            prompt,
            stub,
            no_resume,
        } => {
            let mut turns: Vec<DebriefTurn> = prompt
                .iter()
                .filter(|p| !p.trim().is_empty())
                .map(|p| DebriefTurn::with_minutes(p.trim(), 1.5))
                .collect();

            if turns.is_empty() && !io::stdin().is_terminal() {
                for line in io::stdin().lock().lines() {
                    let line = line.map_err(|e| CliError::Failed(e.to_string()))?;
                    let t = line.trim();
                    if !t.is_empty() {
                        turns.push(DebriefTurn::with_minutes(t, 1.5));
                    }
                }
            }
            if turns.is_empty() {
                turns.push(DebriefTurn::with_minutes(
                    "Summarize key observations and surprises from this leg.",
                    1.5,
                ));
            }

            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let result = if *stub {
                let runner = if *no_resume {
                    StubDebriefRunner::new(Vec::<String>::new())
                } else {
                    StubDebriefRunner::new(["claude", "codex", "agy"])
                };
                run_leg_debrief(home, &mut ledger, leg, &runner, &turns)
            } else {
                let guard = LiveDebriefGuardRunner;
                run_leg_debrief(home, &mut ledger, leg, &guard, &turns)
            }
            .map_err(|e| CliError::Failed(e.to_string()))?;

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&result)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "debrief {} leg={} mode={} provider={}",
                    result.debrief_id,
                    result.leg_id,
                    result.mode.as_str(),
                    result.provider
                );
                println!(
                    "isolation: read_only_snapshot={} disabled_ask={:?} web_search_disabled={}",
                    result.launch_context.read_only_snapshot,
                    result.launch_context.disabled_ask_verbs,
                    result.launch_context.web_search_disabled
                );
                println!("transcript: {}", result.transcript_path.display());
                for line in &result.turns {
                    println!("  [turn {} {}] {}", line.turn, line.role, line.content);
                }
            }
            Ok(0)
        }
    }
}

struct CliStubStrategistRunner;

impl StrategistSessionRunner for CliStubStrategistRunner {
    fn run_session(
        &self,
        ctx: &StrategistSessionContext,
    ) -> hx_bench::common::Result<StrategistSessionResponse> {
        let prompt = ctx
            .owner_prompt
            .as_deref()
            .unwrap_or("Provide strategic summary.");
        let mut reply_lines = vec![format!(
            "Strategist ({}) on goal {}: acknowledged \"{}\".",
            ctx.provider, ctx.goal_id, prompt
        )];
        let mut nb_lines = vec![format!("# Strategist Notebook ({})", ctx.goal_id)];

        if let Some(base) = ctx.snapshot.bases.last() {
            reply_lines.push(format!("Current base: {} ({}).", base.id, base.lineage));
            nb_lines.push(format!("- Base {} on lineage {}.", base.id, base.lineage));
        }
        if let Some(v) = ctx.snapshot.verdicts.last() {
            reply_lines.push(format!(
                "Latest verdict: {} ({}) [{}].",
                v.id, v.outcome, v.id
            ));
            nb_lines.push(format!(
                "- Verdict {} outcome={} mean={} [{}].",
                v.id, v.outcome, v.mean, v.id
            ));
        }
        for leg in &ctx.snapshot.leg_outcomes {
            if !leg.surprises.is_empty() {
                reply_lines.push(format!(
                    "Surprise from leg {} (unsteered={}): {}",
                    leg.leg_id,
                    leg.unsteered,
                    leg.surprises.join("; ")
                ));
            }
        }
        let staged: Vec<&str> = ctx
            .snapshot
            .proposals
            .iter()
            .filter(|p| p.state == "staged")
            .map(|p| p.id.as_str())
            .collect();
        if !staged.is_empty() {
            reply_lines.push(format!("Waiting proposals: {}.", staged.join(", ")));
        }

        let digest_body = reply_lines.join("\n");
        let notebook = nb_lines.join("\n") + "\n";

        Ok(StrategistSessionResponse {
            reply: Some(digest_body.clone()),
            notebook: Some(notebook),
            digest_body: Some(digest_body),
            proposals: Vec::new(),
            attempted_actions: Vec::new(),
            quota_used_delta: 0.002,
            owner_minutes: 2.0,
            tokens: None,
            flagged_discovery_record: None,
        })
    }
}

struct LiveStrategistGuardRunner;

impl StrategistSessionRunner for LiveStrategistGuardRunner {
    fn run_session(
        &self,
        ctx: &StrategistSessionContext,
    ) -> hx_bench::common::Result<StrategistSessionResponse> {
        Err(BenchError::Refused(format!(
            "live_talk_requires_stub_or_tty: refusing unattended live vendor call on provider '{}' for goal '{}' (pass --stub for offline rehearsal; D30/AGENTS.md)",
            ctx.provider, ctx.goal_id
        )))
    }
}

fn handle_talk_command(
    home: &Path,
    goal: Option<&str>,
    message: Option<&str>,
    provider_override: Option<&str>,
    stub: bool,
    json_mode: bool,
) -> Result<i32, CliError> {
    if let Some(p) = provider_override {
        Provider::from_str(p).map_err(|e| CliError::BadArgs(e.to_string()))?;
    }

    let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
    let goal_id = match goal {
        Some(g) => g.to_string(),
        None => latest_goal_id(&ledger)?,
    };
    let (_, charter, _, _) =
        load_charter(&ledger, &goal_id).map_err(|e| CliError::Failed(e.to_string()))?;
    let provider = provider_override
        .map(ToString::to_string)
        .or_else(|| charter.strategist.provider.clone())
        .unwrap_or_else(|| "claude".to_string());

    let owner_prompt = if let Some(msg) = message {
        msg.to_string()
    } else if !io::stdin().is_terminal() {
        let mut buf = String::new();
        io::stdin()
            .read_line(&mut buf)
            .map_err(|e| CliError::Failed(e.to_string()))?;
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            "Give me the latest strategic update.".to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        "Give me the latest strategic update.".to_string()
    };

    let clock = Arc::new(SystemClock);
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock);
    let report = if stub {
        let s = CliStubStrategistRunner;
        runner.run_talk(
            home,
            &mut ledger,
            &goal_id,
            &provider,
            "stub-strategist",
            "0.0.0-stub",
            &owner_prompt,
            &s,
            None,
        )
    } else {
        let g = LiveStrategistGuardRunner;
        runner.run_talk(
            home,
            &mut ledger,
            &goal_id,
            &provider,
            "live",
            "0.0.0",
            &owner_prompt,
            &g,
            None,
        )
    }
    .map_err(|e| CliError::Failed(e.to_string()))?;

    let hard_header =
        build_hard_ledger_header(&ledger, &goal_id).map_err(|e| CliError::Failed(e.to_string()))?;
    let waiting_proposals = list_proposals(&ledger, Some(&goal_id), Some("staged"))
        .map_err(|e| CliError::Failed(e.to_string()))?;

    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "hard_header": hard_header,
                "report": report,
                "waiting_proposals": waiting_proposals,
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!("{}", hard_header.render_markdown());
        if let Some(ref warn) = report.budget_warning {
            println!("{warn}");
        }
        if let Some(ref reply) = report.reply {
            println!("\n{reply}");
        }
        if let Some(ref nb) = report.notebook_hash {
            println!("\nnotebook: {nb}");
        }
        if !waiting_proposals.is_empty() {
            println!("\nstaged proposals awaiting confirmation:");
            for p in &waiting_proposals {
                let desc = p
                    .payload
                    .get("statement")
                    .and_then(Value::as_str)
                    .or(p.question.as_deref())
                    .unwrap_or("");
                println!("  {} action={} {}", p.id, p.action, desc);
            }
        }
    }
    Ok(0)
}

fn handle_proposal_command(
    home: &Path,
    action: &ProposalCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        ProposalCommand::List { goal, all } => {
            let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let state_filter = if *all { None } else { Some("staged") };
            let proposals = list_proposals(&ledger, goal.as_deref(), state_filter)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&proposals)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if proposals.is_empty() {
                println!("proposals: none");
            } else {
                for p in &proposals {
                    let summary = p
                        .payload
                        .get("statement")
                        .and_then(Value::as_str)
                        .or(p.question.as_deref())
                        .unwrap_or("");
                    println!(
                        "{} goal={} action={} state={} {}",
                        p.id, p.goal, p.action, p.state, summary
                    );
                }
            }
            Ok(0)
        }
        ProposalCommand::Accept { id } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let accepted = accept_proposal(&mut ledger, id, "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&accepted)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "accepted proposal {} (action={}, question={}, seq={})",
                    accepted.proposal_id,
                    accepted.action.as_str(),
                    accepted.question_id,
                    accepted.event_seq
                );
            }
            Ok(0)
        }
        ProposalCommand::Reject { id, reason } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev = reject_proposal(&mut ledger, id, reason.as_deref(), "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "proposal_id": id,
                        "state": "rejected",
                        "reason": reason,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "rejected proposal {} (reason={}, seq={})",
                    id,
                    reason.as_deref().unwrap_or("none"),
                    ev.seq
                );
            }
            Ok(0)
        }
    }
}

fn handle_strategist_command(
    home: &Path,
    action: &StrategistCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        StrategistCommand::Status { goal } => {
            let ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let goal_id = match goal {
                Some(g) => g.clone(),
                None => latest_goal_id(&ledger)?,
            };
            let (_, charter, _, _) =
                load_charter(&ledger, &goal_id).map_err(|e| CliError::Failed(e.to_string()))?;
            let enabled = is_strategist_enabled(&ledger, &goal_id)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let mode = effective_strategist_mode(&ledger, &goal_id, &charter)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let hard_header = build_hard_ledger_header(&ledger, &goal_id)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let notebook_hash = ledger
                .get_state(&format!("strategist_note:{goal_id}"))
                .map_err(|e| CliError::Failed(e.to_string()))?
                .and_then(|v| {
                    v.get("notebook")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                });
            let unsteered_lane = ledger
                .get_state(&format!("unsteered_lane:{goal_id}"))
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let waiting_proposals = list_proposals(&ledger, Some(&goal_id), Some("staged"))
                .map_err(|e| CliError::Failed(e.to_string()))?
                .len();

            let last_wakeup: Option<Value> = {
                let mut stmt = ledger
                    .connection()
                    .prepare(
                        "SELECT id, trigger, provider, model, started_at, ended_at \
                         FROM strategist_run WHERE goal = ?1 \
                         ORDER BY started_at DESC, id DESC LIMIT 1",
                    )
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let rows = stmt
                    .query_map([goal_id.as_str()], |r| {
                        Ok(json!({
                            "id": r.get::<_, String>(0)?,
                            "trigger": r.get::<_, String>(1)?,
                            "provider": r.get::<_, String>(2)?,
                            "model": r.get::<_, String>(3)?,
                            "started_at": r.get::<_, String>(4)?,
                            "ended_at": r.get::<_, Option<String>>(5)?,
                        }))
                    })
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                rows.into_iter().next()
            };

            let status_json = json!({
                "goal": goal_id,
                "enabled": enabled,
                "mode": mode.as_str(),
                "provider": charter.strategist.provider,
                "strategist_share_used": hard_header.strategist_share_used,
                "strategist_share_limit": hard_header.strategist_share_limit,
                "last_wakeup": last_wakeup,
                "notebook_hash": notebook_hash,
                "unsteered_lane": unsteered_lane,
                "waiting_proposals": waiting_proposals,
            });

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status_json)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("goal: {goal_id}");
                println!("enabled: {enabled}");
                println!("mode: {}", mode.as_str());
                println!(
                    "provider: {}",
                    charter.strategist.provider.as_deref().unwrap_or("unset")
                );
                println!(
                    "strategist_share: {:.4}/{:.4}",
                    hard_header.strategist_share_used, hard_header.strategist_share_limit
                );
                if let Some(ref lw) = last_wakeup {
                    println!(
                        "last_wakeup: {} ({}, {}, {})",
                        lw["id"].as_str().unwrap_or(""),
                        lw["trigger"].as_str().unwrap_or(""),
                        lw["provider"].as_str().unwrap_or(""),
                        lw["started_at"].as_str().unwrap_or("")
                    );
                } else {
                    println!("last_wakeup: none");
                }
                println!(
                    "notebook_hash: {}",
                    notebook_hash.as_deref().unwrap_or("none")
                );
                let lane_str = unsteered_lane
                    .as_ref()
                    .and_then(|v| v.get("lane_id").and_then(Value::as_str))
                    .unwrap_or("none");
                println!("unsteered_lane: {lane_str}");
                println!("waiting_proposals: {waiting_proposals}");
            }
            Ok(0)
        }
        StrategistCommand::Enable { goal } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev = set_strategist_enabled(&mut ledger, goal, true, "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "goal": goal,
                        "enabled": true,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("strategist enabled for goal {goal} (seq={})", ev.seq);
            }
            Ok(0)
        }
        StrategistCommand::Disable { goal } => {
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev = set_strategist_enabled(&mut ledger, goal, false, "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "goal": goal,
                        "enabled": false,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("strategist disabled for goal {goal} (seq={})", ev.seq);
            }
            Ok(0)
        }
        StrategistCommand::Mode { goal, mode } => {
            let parsed =
                StrategistMode::parse(mode).map_err(|e| CliError::BadArgs(e.to_string()))?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev = set_strategist_mode(&mut ledger, goal, parsed, "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "goal": goal,
                        "mode": parsed.as_str(),
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "strategist mode for goal {goal} set to {} (seq={})",
                    parsed.as_str(),
                    ev.seq
                );
            }
            Ok(0)
        }
        StrategistCommand::Reset { goal, provider } => {
            if let Some(p) = provider {
                Provider::from_str(p).map_err(|e| CliError::BadArgs(e.to_string()))?;
            }
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let (_, charter, _, _) =
                load_charter(&ledger, goal).map_err(|e| CliError::Failed(e.to_string()))?;
            let eff_provider = provider
                .clone()
                .or_else(|| charter.strategist.provider.clone())
                .unwrap_or_else(|| "claude".to_string());
            let mut runner =
                StrategistRunner::new(StrategistRunnerConfig::default(), Arc::new(SystemClock));
            let nb_hash = runner
                .reset_strategist_session(
                    &mut ledger,
                    goal,
                    &eff_provider,
                    "stub-strategist",
                    "0.0.0-stub",
                )
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "goal": goal,
                        "provider": eff_provider,
                        "notebook_hash": nb_hash,
                        "compacted": true,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "strategist session reset for goal {goal} (provider={eff_provider}, notebook={nb_hash})"
                );
            }
            Ok(0)
        }
    }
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
            Cli::try_parse_from(["hx", "attest", "post", "action_terms", "permitted"])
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
            Cli::try_parse_from([
                "hx",
                "approve",
                "--block",
                "blk123",
                "--expires",
                "2030-01-01T00:00:00Z"
            ])
            .unwrap()
            .command,
            SubCommand::Approve { block: Some(_), .. }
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
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m5", "M5-T01"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M5 { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "goal", "new", "--from-pack"])
                .unwrap()
                .command,
            SubCommand::Goal {
                action: GoalCommand::New {
                    from_pack: true,
                    ..
                }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "goal", "show", "g1"])
                .unwrap()
                .command,
            SubCommand::Goal {
                action: GoalCommand::Show { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "goal", "amend", "g1", "charter.toml"])
                .unwrap()
                .command,
            SubCommand::Goal {
                action: GoalCommand::Amend { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "goal", "close", "g1", "--state", "ended"])
                .unwrap()
                .command,
            SubCommand::Goal {
                action: GoalCommand::Close { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "judge", "list"])
                .unwrap()
                .command,
            SubCommand::Judge {
                action: JudgeCommand::List { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "judge", "show", "k1"])
                .unwrap()
                .command,
            SubCommand::Judge {
                action: JudgeCommand::Show { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "judge", "adopt", "m1"])
                .unwrap()
                .command,
            SubCommand::Judge {
                action: JudgeCommand::Adopt { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "judge", "test", "k1"])
                .unwrap()
                .command,
            SubCommand::Judge {
                action: JudgeCommand::Test { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "judge", "lock", "k1"])
                .unwrap()
                .command,
            SubCommand::Judge {
                action: JudgeCommand::Lock { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "judge", "rule", "c1", "--uphold"])
                .unwrap()
                .command,
            SubCommand::Judge {
                action: JudgeCommand::Rule { uphold: true, .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "rate", "--set", "n1", "--minutes", "10"])
                .unwrap()
                .command,
            SubCommand::Rate { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "act", "list"]).unwrap().command,
            SubCommand::Act {
                action: ActCommand::List { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "act", "done", "a1", "--id", "ext-1"])
                .unwrap()
                .command,
            SubCommand::Act {
                action: ActCommand::Done { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "observe", "import", "past_posts.json"])
                .unwrap()
                .command,
            SubCommand::Observe {
                action: ObserveCommand::Import { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "feed", "--goal", "g3", "--follow"])
                .unwrap()
                .command,
            SubCommand::Feed { follow: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "leg", "debrief", "l9", "--prompt", "hi", "--stub"])
                .unwrap()
                .command,
            SubCommand::Leg {
                action: LegCommand::Debrief { stub: true, .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "talk", "g3", "--message", "status", "--stub"])
                .unwrap()
                .command,
            SubCommand::Talk { stub: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "proposal", "list", "--goal", "g3"])
                .unwrap()
                .command,
            SubCommand::Proposal {
                action: ProposalCommand::List { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "proposal", "accept", "pr1"])
                .unwrap()
                .command,
            SubCommand::Proposal {
                action: ProposalCommand::Accept { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "proposal", "reject", "pr2", "--reason", "not now"])
                .unwrap()
                .command,
            SubCommand::Proposal {
                action: ProposalCommand::Reject { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "strategist", "status", "g3"])
                .unwrap()
                .command,
            SubCommand::Strategist {
                action: StrategistCommand::Status { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "strategist", "enable", "g3"])
                .unwrap()
                .command,
            SubCommand::Strategist {
                action: StrategistCommand::Enable { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "strategist", "disable", "g3"])
                .unwrap()
                .command,
            SubCommand::Strategist {
                action: StrategistCommand::Disable { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "strategist", "mode", "g3", "file"])
                .unwrap()
                .command,
            SubCommand::Strategist {
                action: StrategistCommand::Mode { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "strategist", "reset", "g3"])
                .unwrap()
                .command,
            SubCommand::Strategist {
                action: StrategistCommand::Reset { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "test", "m6", "M6-T01"])
                .unwrap()
                .command,
            SubCommand::Test {
                target: TestCommand::M6 { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "tui"]).unwrap().command,
            SubCommand::Tui {
                demo: false,
                refresh_ms: 2000
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "tui", "--demo", "--refresh-ms", "500"])
                .unwrap()
                .command,
            SubCommand::Tui {
                demo: true,
                refresh_ms: 500
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "ui", "--demo"]).unwrap().command,
            SubCommand::Tui {
                demo: true,
                refresh_ms: 2000
            }
        ));
    }

    #[test]
    fn tui_and_ui_help_flags_render_cleanly() {
        let err_tui = Cli::try_parse_from(["hx", "tui", "--help"]).unwrap_err();
        assert_eq!(err_tui.kind(), clap::error::ErrorKind::DisplayHelp);
        let tui_help = err_tui.to_string();
        assert!(tui_help.contains("--demo"));
        assert!(tui_help.contains("--refresh-ms"));

        let err_ui = Cli::try_parse_from(["hx", "ui", "--help"]).unwrap_err();
        assert_eq!(err_ui.kind(), clap::error::ErrorKind::DisplayHelp);
        let ui_help = err_ui.to_string();
        assert!(ui_help.contains("--demo"));
        assert!(ui_help.contains("--refresh-ms"));
    }
}
