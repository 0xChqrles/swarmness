//! `hx` CLI binary (`docs/spec/09-owner-controls.md`, M0 + M1).
//!
//! Exit codes:
//! - 0: success / all tests passed / no blocking doctor item is `no` or `unknown`
//! - 1: refused / failed / `not run` (in `hx test`) / blocking doctor item failed or unknown
//! - 2: wrong command line arguments
//! - 3: no answer from supervisor in time (or second supervisor instance)

mod judge_plan_cmd;
mod m0_tests;
mod m1_tests;
mod m2_tests;
mod m3_tests;
mod m4_tests;
mod m5_tests;
mod m6_tests;
mod open;
mod supervisor_cmd;

use chrono::{DateTime, Duration, Utc};
use clap::{Parser, Subcommand};
use hx_adapters::clock::SystemClock;
use hx_adapters::quota::default_window_duration;
use hx_bench::audit::{AuditCaseSource, AuditEntryCase, AuditOwnerPair, AuditVault};
use hx_bench::bench::is_old_lock;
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
    lock_new_judge_version, record_suite_report_and_maybe_mark_tested, rule_on_judge_issue,
    run_pairwise_judge_suite, JudgeSuiteReport, PairwiseSuiteConfig, SuiteTestStatus, SUITE_TESTS,
};
use hx_bench::morning::{
    build_morning_view, format_duration_short, format_status_one_screen, parse_duration_str,
    read_status_view, write_morning_view_file,
};
use hx_bench::pairwise::{
    load_toy_taste_anchors, normalize_item_text, AnchorItem, AnchorPair, AnchorSet,
    BlindOwnerPrompt, NormalizedItem, OwnerRatingBudget,
};
use hx_bench::program_suite::{
    files_outside_the_lock, judge_files, run_program_suite, ProgramSuite,
};
use hx_bench::service_unit::{
    try_render_launchd_plist, try_render_systemd_service, ServiceUnitConfig,
};
use hx_bench::strategist_runner::{
    StrategistRunner, StrategistRunnerConfig, StrategistSessionContext, StrategistSessionResponse,
    StrategistSessionRunner,
};
use hx_bench::supervisor::{send_owner_command, OwnerCommand, SupervisorLock};
use hx_core::{
    accept_proposal, adopt_measurement_plan, amend_charter, build_hard_ledger_header,
    build_team_feed, charter_from_pack, close_charter, compute_slot_clearance,
    default_provider_slots, done_evidence, effective_strategist_mode, has_goals, import_notes,
    is_strategist_enabled, list_effective_provider_slots, list_proposals, list_routing_rules,
    load_charter, load_fleet_config, open_goals, record_charter, reject_proposal,
    remove_provider_slot, remove_routing_rule, run_pack_conformance, select_slot_for_task,
    set_fleet_config, set_slot_enabled, set_slot_share_pct, set_strategist_enabled,
    set_strategist_mode, sha256_hex, slot_overflow_attested_off, unread_limits,
    upsert_provider_slot, upsert_routing_rule, validate_identifier, validate_measurement_plan,
    validate_new_measurement_plan, Charter, CharterState, CheckStatus, FleetResourceConfig,
    HxCoreError, JudgeKind, JudgeState, Ledger, LockedAnchors, LockedExploit, LockedFileEntry,
    Pack, PrivacyClass, ProposalRecord, ProviderSlot, RouteDecisionMode, RouteFallback,
    RouteTaskRequest, RoutingRule, SlotRuntimeState, StagePart, StageType, StrategistMode,
    TypedEvidence, ValidatedPlan, DEFAULT_SLOT_MAX_CONCURRENT, DEFAULT_SLOT_SHARE_PCT,
    VALID_ROUTING_QUESTION_KINDS,
};
use hx_judge::{PairChoice, SplitMix64};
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
use std::io::{self, BufRead, IsTerminal, Read, Write};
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
        BenchError::EvaluatorUnavailable(msg)
        | BenchError::SupervisorSilent(msg)
        | BenchError::ResultUnknown(msg) => CliError::SupervisorTimeout(msg),
        BenchError::SupervisorAlreadyRunning => CliError::SupervisorTimeout(
            "supervisor is running (holds supervisor.lockfile); stop the supervisor before running direct mutating commands"
                .to_string(),
        ),
        other => CliError::Failed(other.to_string()),
    }
}

fn acquire_write_lock(home: &Path) -> Result<SupervisorLock, CliError> {
    SupervisorLock::acquire(home).map_err(map_control_err)
}

fn open_ledger_read_only(home: &Path) -> Result<Ledger, CliError> {
    Ledger::open_read_only(home).map_err(|e| CliError::Failed(e.to_string()))
}

fn try_open_ledger_read_only(home: &Path) -> Result<Option<Ledger>, CliError> {
    if home.is_file() {
        return Err(CliError::Failed(format!(
            "home path '{}' is a file, not a directory",
            home.display()
        )));
    }
    let view_path = home.join("ledger/view.sqlite");
    let events_path = home.join("ledger/events.jsonl");
    if !view_path.exists() && !events_path.exists() {
        return Ok(None);
    }
    open_ledger_read_only(home).map(Some)
}

fn map_routing_err(err: HxCoreError) -> CliError {
    match err {
        HxCoreError::Epistemic(msg) => CliError::BadArgs(msg),
        other => CliError::Failed(other.to_string()),
    }
}

fn map_service_err(err: BenchError) -> CliError {
    match err {
        BenchError::InvalidJob(msg) => CliError::BadArgs(msg),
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
        /// Goal this measurement is for (defaults to the only open goal).
        #[arg(long)]
        goal: Option<String>,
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

    /// Run the supervisor in the foreground until SIGINT or SIGTERM.
    Supervisor {
        /// Folder for the legs' working copies (default: $HX_WORK).
        #[arg(long)]
        work: Option<PathBuf>,
    },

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
        /// Goal the question belongs to (defaults to the only open goal).
        #[arg(long)]
        goal: Option<String>,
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

    /// Manage multi-account subscription slots and per-slot `%` quota share budgets (D65).
    Slot {
        #[command(subcommand)]
        action: SlotCommand,
    },

    /// Manage task-type routing overrides and explain usage-driven slot selection (D66).
    Route {
        #[command(subcommand)]
        action: RouteCommand,
    },

    /// Inspect or configure the fleet-wide parallelism dial and auto-balance toggle (D66).
    Fleet {
        /// Hard ceiling on total concurrent legs across all slots (`>= 1`).
        #[arg(long = "max-legs")]
        max_legs: Option<u32>,
        /// Enable or disable usage-driven automatic load balancing (`true` or `false`).
        #[arg(long = "auto-balance")]
        auto_balance: Option<bool>,
    },

    /// Render portable systemd and launchd service units for unattended supervision (D68).
    Service {
        #[command(subcommand)]
        action: ServiceCommand,
    },

    /// Open the owner's screen: what the swarm knows, what it won, what waits for you.
    #[command(visible_alias = "ui")]
    Tui {
        /// Explore an invented ledger in a temporary directory.
        #[arg(long)]
        demo: bool,
        /// How often to look for new records, in milliseconds.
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
enum SlotCommand {
    /// List configured or effective default provider slots.
    List,
    /// Add or update a named provider subscription slot.
    Add {
        /// Unique slot identifier (e.g. `claude:1`, `codex:main`).
        slot_id: String,
        /// Official vendor CLI: `claude`, `codex`, or `agy`.
        #[arg(long)]
        vendor: String,
        /// Optional pinned model label passed to the vendor CLI.
        #[arg(long)]
        model: Option<String>,
        /// Percentage of the slot's quota window the swarm may use (`0..=100`, default `85.0`).
        #[arg(long, default_value_t = DEFAULT_SLOT_SHARE_PCT, allow_negative_numbers = true)]
        share: f64,
        /// Maximum simultaneous legs on this slot (`>= 1`, default `1`).
        #[arg(long = "max-concurrent", default_value_t = DEFAULT_SLOT_MAX_CONCURRENT)]
        max_concurrent: u32,
        /// Optional isolated local CLI profile directory for this slot.
        #[arg(long = "profile-dir")]
        profile_dir: Option<String>,
        /// Add the slot in disabled state (`enabled = false`).
        #[arg(long)]
        disabled: bool,
    },
    /// Update the `%` quota budget (`0..=100`) allocated to a slot.
    Share {
        /// Target slot identifier.
        slot_id: String,
        /// Quota share percentage (`0..=100`).
        #[arg(allow_negative_numbers = true)]
        pct: f64,
    },
    /// Enable dispatch to a slot.
    Enable {
        /// Target slot identifier.
        slot_id: String,
    },
    /// Disable dispatch to a slot.
    Disable {
        /// Target slot identifier.
        slot_id: String,
    },
    /// Remove a configured slot from the ledger.
    Remove {
        /// Target slot identifier.
        slot_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum RouteCommand {
    /// List all active routing rules.
    List,
    /// Create or update an explicit task-type routing override.
    Set {
        /// Question kind (`*`, `account`, `build`, `lift`, `combine`, `measure-design`, `judge-build`, `break`).
        #[arg(long)]
        kind: String,
        /// Preferred slot identifier (e.g. `claude:1`).
        #[arg(long)]
        slot: Option<String>,
        /// Preferred model family (`claude`, `gpt`, or `gemini`).
        #[arg(long)]
        family: Option<String>,
        /// Preferred pinned model label.
        #[arg(long)]
        model: Option<String>,
        /// Optional goal ID scope.
        #[arg(long)]
        goal: Option<String>,
        /// Optional task/workstream tag filter.
        #[arg(long)]
        tag: Option<String>,
        /// Fallback behavior when no preferred slot is eligible (`auto` or `wait`).
        #[arg(long, default_value = "auto")]
        fallback: String,
        /// Optional human rationale note.
        #[arg(long)]
        note: Option<String>,
        /// Optional explicit rule ID (auto-generated `rrN` when omitted).
        #[arg(long)]
        id: Option<String>,
    },
    /// Remove a routing rule by ID.
    Clear {
        /// Routing rule identifier (e.g. `rr1`).
        rule_id: String,
    },
    /// Dry-run deterministic slot selection and print candidate headroom breakdown (read-only).
    Explain {
        /// Question kind (`account`, `build`, `lift`, `combine`, `measure-design`, `judge-build`, `break`).
        #[arg(long)]
        kind: String,
        /// Optional goal ID scope.
        #[arg(long)]
        goal: Option<String>,
        /// Optional task/workstream tag.
        #[arg(long)]
        tag: Option<String>,
        /// Task privacy class (`open` or `private`, default `private`).
        #[arg(long, default_value = "private")]
        class: String,
        /// Simulate an unsteered exploratory lane (bypasses explicit routing rules per D62).
        #[arg(long)]
        unsteered: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ServiceCommand {
    /// Print a hardened systemd service unit or macOS launchd plist to stdout (read-only).
    Print {
        /// Render a hardened Linux `systemd` service unit.
        #[arg(long)]
        systemd: bool,
        /// Render a macOS `launchd` LaunchAgent XML plist.
        #[arg(long)]
        launchd: bool,
        /// Path to the `hx` binary (defaults to current executable or `/usr/local/bin/hx`).
        #[arg(long = "hx-bin")]
        hx_bin: Option<PathBuf>,
        /// Path to the problem pack directory (defaults to `--pack`, `$HX_PACK`, or `<home>/pack`).
        #[arg(long = "pack-dir")]
        pack_dir: Option<PathBuf>,
        /// Folder for the legs' working copies, written into the unit as `HX_WORK`.
        #[arg(long = "work-dir")]
        work_dir: Option<PathBuf>,
        /// Optional OS user name for system-wide service units (omitted emits a user unit).
        #[arg(long)]
        user: Option<String>,
        /// Restart delay in seconds after unexpected exit (`>= 1`, default `15`).
        #[arg(long = "restart-sec", default_value_t = 15)]
        restart_sec: u32,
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
    /// Record a measurement plan that the owner supplies (adopts nothing).
    Plan {
        /// Goal ID the plan is for (e.g. `g1`).
        goal: String,
        /// Path to the plan TOML file.
        plan_toml: PathBuf,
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
        /// Optional real panel JSON file for M3-T01 (5+ public trees with official scores & local means).
        #[arg(long = "panel")]
        panel: Option<PathBuf>,
        /// Optional private recorded-history fixtures directory for M3-T02 (and optional panel.json for M3-T01).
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
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(code) = open::early(&args) {
        std::process::exit(code);
    }
    let cli = Cli::parse();
    let json_mode = cli.json;
    let code = match dispatch(cli) {
        Ok(c) => c,
        Err(err) => {
            if json_mode {
                let payload = json!({
                    "error": err.to_string(),
                    "exit_code": err.exit_code(),
                });
                eprintln!(
                    "{}",
                    serde_json::to_string(&payload)
                        .unwrap_or_else(|_| format!("{{\"error\":\"{err}\"}}"))
                );
            } else {
                eprintln!("error: {err}");
            }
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
            ref goal,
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

            let _lock = acquire_write_lock(&home)?;
            let mut bench = BenchService::open(&home, &pack_dir, &repo_dir)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let goal = goal_to_measure(bench.ledger(), goal.as_deref())?;
            if let Some(ref g) = goal {
                if !json_mode {
                    println!("goal: {g}");
                }
            }
            let has_goal = goal.is_some();
            bench.set_goal(goal);

            // The base: --base, else the ledger's latest, else without a goal the parent commit.
            let named_base = match base {
                Some(b) => Some(resolve_git_rev(&repo_dir, b)?),
                None => None,
            };
            let recorded_base = match named_base {
                Some(_) => None,
                None => bench
                    .ledger()
                    .latest_base()
                    .map_err(|e| CliError::Failed(e.to_string()))?,
            };
            if has_goal && recorded_base.is_none() {
                // Preparing a base records it, and what is refused must record none.
                let refusal = bench
                    .refusal_before_the_base(named_base.as_deref())
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                if let Some((reason, detail)) = refusal {
                    return Err(CliError::Failed(format!("{}: {detail}", reason.as_str())));
                }
                if named_base.is_none() {
                    return Err(CliError::BadArgs(
                        "no base is recorded yet: name the commit that the work starts from with --base"
                            .to_string(),
                    ));
                }
            }
            let (base_commit, base_artifact, base_expected_path) = if let Some(b_sha) = named_base {
                let rec = bench
                    .prepare_base(&b_sha, &eval_agent)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                (b_sha, rec.hash, rec.expected_path)
            } else if let Some((_bid, b_commit, b_art, _lin)) = recorded_base {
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
                            if let Some(ref wire) = final_verdict.verdict.tripwire {
                                println!("not accepted, whatever it gains: it breaks the limit that tripwire {wire} watches");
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
            if !s_official.is_finite() || s_official < 0.0 {
                return Err(CliError::BadArgs(
                    "--s-official must be finite and >= 0.0".to_string(),
                ));
            }
            if !s_local.is_finite() || s_local < 0.0 {
                return Err(CliError::BadArgs(
                    "--s-local must be finite and >= 0.0".to_string(),
                ));
            }
            if !bad_draw.is_finite() || !(0.0..1.0).contains(&bad_draw) {
                return Err(CliError::BadArgs(
                    "--bad-draw must be finite and within [0.0, 1.0)".to_string(),
                ));
            }
            if exclusive_runs == 0 {
                return Err(CliError::BadArgs(
                    "--exclusive-runs must be >= 1".to_string(),
                ));
            }
            if let Some(pm) = predicted_mean {
                if !pm.is_finite() {
                    return Err(CliError::BadArgs(
                        "--predicted-mean must be finite".to_string(),
                    ));
                }
            }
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
            let _lock = acquire_write_lock(&home)?;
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
                None => {
                    let cal = bench
                        .ledger()
                        .latest_calibration(&lin, &evaluator_id)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let verdict_mean = latest_verdict_mean_for_tree(bench.ledger(), tree)?;
                    match (cal, verdict_mean) {
                        (Some(c), Some(vm)) => c.official_mean + vm,
                        (Some(c), None) => c.official_mean,
                        (None, Some(vm)) => vm,
                        (None, None) => 0.0,
                    }
                }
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

            let _lock = acquire_write_lock(&home)?;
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

        SubCommand::Attest { ref args, ref note } => match args.len() {
            0 => {
                let ledger = open_ledger_read_only(&home)?;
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
                            "attestation must never contain an account email or handle".to_string(),
                        ));
                    }
                    let _lock = acquire_write_lock(&home)?;
                    let mut ledger =
                        Ledger::open(&home).map_err(|e| CliError::Failed(e.to_string()))?;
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
                let provider =
                    Provider::from_str(&args[0]).map_err(|e| CliError::BadArgs(e.to_string()))?;
                let subject = AttestSubject::from_str(&args[1])
                    .map_err(|e| CliError::BadArgs(e.to_string()))?;
                let _lock = acquire_write_lock(&home)?;
                let mut ledger =
                    Ledger::open(&home).map_err(|e| CliError::Failed(e.to_string()))?;
                let rec = record_attest_to_ledger(
                    &mut ledger,
                    provider,
                    subject,
                    &args[2],
                    note.as_deref(),
                )
                .map_err(|e| match e {
                    BenchError::InvalidAttestation(msg) => CliError::BadArgs(msg),
                    other => CliError::Failed(other.to_string()),
                })?;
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
        },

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

        SubCommand::Supervisor { ref work } => {
            supervisor_cmd::run(&cli, &home, work.as_deref(), json_mode)
        }

        SubCommand::Ask {
            ref kind,
            ref pool,
            target,
            ref class,
            ref goal,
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
                    goal: goal.clone(),
                },
                Utc::now(),
                StdDuration::from_secs(15),
            )
            .map_err(map_control_err)?;
            if resp
                .data
                .as_ref()
                .is_some_and(|d| d["reason"] == "several_goals")
            {
                return Err(CliError::BadArgs(resp.message));
            }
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
            let report = if dry_run {
                if home.join("ledger").join("view.sqlite").exists() {
                    let mut ledger = open_ledger_read_only(&home)?;
                    import_notes(&mut ledger, &notes_text, true)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                } else {
                    let tmp = tempfile::TempDir::new()
                        .map_err(|e| CliError::Failed(format!("tempdir: {e}")))?;
                    let mut ledger =
                        Ledger::open(tmp.path()).map_err(|e| CliError::Failed(e.to_string()))?;
                    import_notes(&mut ledger, &notes_text, true)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                }
            } else {
                let _lock = acquire_write_lock(&home)?;
                let mut ledger =
                    Ledger::open(&home).map_err(|e| CliError::Failed(e.to_string()))?;
                import_notes(&mut ledger, &notes_text, false)
                    .map_err(|e| CliError::Failed(e.to_string()))?
            };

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
            Ok(if report.kept == 0 { 1 } else { 0 })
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

        SubCommand::Observe { ref action } => {
            handle_observe_command(&cli, &home, action, json_mode)
        }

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

        SubCommand::Slot { ref action } => handle_slot_command(&home, action, json_mode),

        SubCommand::Route { ref action } => handle_route_command(&home, action, json_mode),

        SubCommand::Fleet {
            max_legs,
            auto_balance,
        } => handle_fleet_command(&home, max_legs, auto_balance, json_mode),

        SubCommand::Service { ref action } => {
            handle_service_command(&cli, &home, action, json_mode)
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
                            CheckStatus::NotApplicable => "n/a",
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
                let results = run_m0_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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
                let results = run_m1_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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
                let results = run_m2_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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
                panel,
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
                    panel_file: panel.clone(),
                    real_fixtures_dir: real_fixtures.clone(),
                    hx_eval_bin: find_hx_eval_binary(),
                    hx_stub_bin: find_sibling_binary("hx-stub", "HX_STUB_BIN"),
                    hx_ask_bin: find_sibling_binary("hx-ask", "HX_ASK_BIN"),
                };
                let results = run_m3_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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
                let results = run_m4_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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
                let results = run_m5_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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
                let results = run_m6_suite(test_id.as_deref(), &opts).map_err(CliError::Failed)?;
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

fn latest_verdict_mean_for_tree(ledger: &Ledger, tree: &str) -> Result<Option<f64>, CliError> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT v.mean \
             FROM verdict v \
             INNER JOIN series s ON v.series = s.id \
             LEFT JOIN artifact a ON s.artifact = a.hash \
             WHERE v.outcome <> 'continue' \
               AND s.use <> 'ceiling' \
               AND (s.artifact = ?1 OR a.commit_hash = ?1 OR s.id = ?1) \
             ORDER BY v.at DESC, v.jobs_used DESC \
             LIMIT 1",
        )
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let rows: Vec<f64> = stmt
        .query_map([tree], |r| r.get(0))
        .map_err(|e| CliError::Failed(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| CliError::Failed(e.to_string()))?;
    Ok(rows.into_iter().find(|v| v.is_finite()))
}

fn check_action_approval_condition(
    ledger: &Ledger,
    goal_id: &str,
    subject_label: &str,
    cond: ApprovalCondition,
) -> Result<(), CliError> {
    let report = build_goal_show_report(ledger, goal_id, None, None)
        .map_err(|e| CliError::Failed(e.to_string()))?;
    match report.forecast_chance {
        Some(live_p) if cond.holds(live_p) => Ok(()),
        Some(live_p) => Err(CliError::Failed(format!(
            "approval condition '{}' does not hold for {subject_label} (live forecast chance = {:.4})",
            cond.to_expr(),
            live_p
        ))),
        None => Err(CliError::Failed(format!(
            "approval condition '{}' cannot be satisfied for {subject_label}: {}",
            cond.to_expr(),
            report.chance_display
        ))),
    }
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
        let ledger = open_ledger_read_only(home)?;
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

    // Parse `--if` syntax up front so malformed conditions ALWAYS exit 2 (BadArgs).
    let parsed_cond = match condition {
        Some(expr) => {
            Some(ApprovalCondition::parse(expr).map_err(|e| CliError::BadArgs(e.to_string()))?)
        }
        None => None,
    };

    // 2. Block approval mode (M5): `hx approve --block <block-hash> --expires <rfc3339>`.
    if let Some(bh) = block_hash {
        let expires_str = expires.ok_or_else(|| {
            CliError::BadArgs(
                "hx approve --block <block-hash> requires --expires <rfc3339>".to_string(),
            )
        })?;
        let expires_at = parse_rfc3339_utc(expires_str)?;
        let _lock = acquire_write_lock(home)?;
        let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
        let (action_ids, ordered_hashes) = find_actions_for_block(&ledger, bh)?;
        if let Some(cond) = parsed_cond {
            let block_goals: BTreeSet<String> = list_actions(&ledger, None, None)
                .map_err(|e| CliError::Failed(e.to_string()))?
                .into_iter()
                .filter(|a| action_ids.iter().any(|id| id == &a.id))
                .map(|a| a.goal)
                .collect();
            for gid in &block_goals {
                check_action_approval_condition(&ledger, gid, &format!("block '{bh}'"), cond)?;
            }
        }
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
                    "condition": parsed_cond.map(ApprovalCondition::to_expr),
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
        if enabled && (expires_at.is_none() || parsed_cond.is_none()) {
            return Err(CliError::BadArgs(
                "--standing on requires both --expires <rfc3339> and --if \"chance >= <number>\""
                    .to_string(),
            ));
        }
        let _lock = acquire_write_lock(home)?;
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
        let _lock = acquire_write_lock(home)?;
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

    let _lock = acquire_write_lock(home)?;
    let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;

    // Check release first; if no matching release exists, try action payload hash (M5).
    if let Ok(release_id) =
        find_release_for_tree(&ledger, hash, explicit_release, &["staged", "approved"])
    {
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

    // Enforce `--if` condition on action payload approvals too (never silently ignore it!).
    if let Some(cond) = parsed_cond {
        check_action_approval_condition(&ledger, &act.goal, &format!("action '{}'", act.id), cond)?;
    }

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
                "condition": parsed_cond.map(ApprovalCondition::to_expr),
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
        if let Some(cond) = parsed_cond {
            println!("condition: {}", cond.to_expr());
        }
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

            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let goal_id = match id {
                Some(g) => g.clone(),
                None => ledger
                    .next_id("g")
                    .map_err(|e| CliError::Failed(e.to_string()))?,
            };
            if load_charter(&ledger, &goal_id).is_ok() {
                return Err(CliError::Failed(format!(
                    "goal {goal_id} exists already; choose another --id, or change it with hx goal amend"
                )));
            }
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
            let ledger = open_ledger_read_only(home)?;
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
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let (ev, supersedes_judge) =
                amend_charter(&mut ledger, goal, &raw_toml, reason, "owner")
                    .map_err(|e| CliError::Failed(e.to_string()))?;

            let mut superseded_judges = Vec::new();
            if supersedes_judge {
                let non_terminal_rows: Vec<(String, String)> = {
                    let mut stmt = ledger
                        .connection()
                        .prepare(
                            "SELECT id, state FROM judge \
                             WHERE goal = ?1 AND state IN ('proposed', 'building', 'tested', 'locked')",
                        )
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let rows = stmt
                        .query_map([goal.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                        .map_err(|e| CliError::Failed(e.to_string()))?
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    rows
                };
                for (jid, cur_state) in non_terminal_rows {
                    // Locked judges become `superseded`; pre-lock drafts (`proposed`/`building`/`tested`)
                    // transition to terminal `rejected` per `JudgeState::can_transition_to`, preventing
                    // any old-charter judge from ever being locked.
                    let next_state = if cur_state == "locked" {
                        JudgeState::Superseded
                    } else {
                        JudgeState::Rejected
                    };
                    ledger
                        .append(
                            "judge.changed",
                            "owner",
                            json!({
                                "id": jid,
                                "goal": goal,
                                "state": next_state.as_str(),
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
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            // The ledger holds the evidence; what the owner typed only has to agree with it.
            let evidence = if target == CharterState::Done {
                let typed = TypedEvidence {
                    metric: metric.clone(),
                    value: *value,
                    origin: origin.clone(),
                    rung: rung.clone(),
                    record: record.clone(),
                };
                let found = done_evidence(&ledger, goal, &typed)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                Some(found.map_err(|why| {
                    CliError::Failed(format!("goal {goal} is not closed as done: {why}"))
                })?)
            } else {
                None
            };
            let found = evidence.as_ref().map_or(String::new(), |e| {
                let record = e.record_id.as_deref().unwrap_or("no record");
                format!(": {} is {} ({record})", e.metric, e.value)
            });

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
                        "evidence": evidence,
                        "seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("closed goal {goal} as {}{found}", target.as_str());
            }
            Ok(0)
        }
    }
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

/// What the owner reads while the best version was only judged by an earlier judge.
fn judge_again(judge: &JudgeRow, commit: &str) -> String {
    format!(
        "the current best has not been judged again under {}; run hx measure {commit} --goal {} --wait",
        judge.id, judge.goal
    )
}

/// A `program` judge is locked only with a report that names the twelve tests of the suite and
/// shows no fault, for the pack as it is now (`11-goals-and-judges.md` §6.2).
fn refuse_unfinished_report(
    ledger: &Ledger,
    judge: &JudgeRow,
    files: &[LockedFileEntry],
) -> Result<(), CliError> {
    let id = &judge.id;
    let blob = judge.report_hash.as_deref();
    let report: Option<JudgeSuiteReport> = blob
        .and_then(|hash| ledger.read_blob(hash).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let named = report.as_ref().map_or(0, JudgeSuiteReport::tests_named);
    let of = SUITE_TESTS.len();
    if named < of {
        return Err(CliError::Failed(format!(
            "the report of {id} names {named} tests of {of}; run hx judge test {id}"
        )));
    }
    let same_files = report.as_ref().is_some_and(|r| r.files == files);
    let left: Vec<String> = report
        .map(|r| [r.failed, r.not_run].concat())
        .unwrap_or_default();
    if !left.is_empty() {
        return Err(CliError::Failed(format!(
            "the last test of {id} failed or did not run {}; repair it and run hx judge test {id}",
            left.join(", ")
        )));
    }
    if !same_files {
        return Err(CliError::Failed(format!(
            "the pack changed since {id} was tested; run hx judge test {id}"
        )));
    }
    Ok(())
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
    anchor_set: Option<&AnchorSet>,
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

    // Compute real owner retest self-agreement when an anchor set with retest pairs is present.
    let retest_agreement = if let Some(set) = anchor_set {
        let mut first_by_ab: BTreeMap<(String, String), PairChoice> = BTreeMap::new();
        for p in set.pairs.iter().filter(|p| p.use_kind != "retest") {
            if let Some(&c) = choices.get(&p.id) {
                first_by_ab.entry((p.a.clone(), p.b.clone())).or_insert(c);
            }
        }
        let mut retest_total = 0usize;
        let mut retest_agreed = 0usize;
        for p in set.pairs.iter().filter(|p| p.use_kind == "retest") {
            let Some(&rc) = choices.get(&p.id) else {
                continue;
            };
            let prior = first_by_ab
                .get(&(p.a.clone(), p.b.clone()))
                .copied()
                .or_else(|| {
                    first_by_ab
                        .get(&(p.b.clone(), p.a.clone()))
                        .map(|&c| match c {
                            PairChoice::A => PairChoice::B,
                            PairChoice::B => PairChoice::A,
                            PairChoice::Tie => PairChoice::Tie,
                        })
                });
            if let Some(prev) = prior {
                if prev != PairChoice::Tie {
                    retest_total += 1;
                    if prev == rc {
                        retest_agreed += 1;
                    }
                }
            }
        }
        if retest_total > 0 {
            Some((retest_agreed as f64) / (retest_total as f64))
        } else {
            None
        }
    } else {
        None
    };

    Ok((choices, retest_agreement))
}

/// The goal of `hx measure`: the one named, else the only open one. `None` in a ledger without
/// any goal (`09-owner-controls.md`, `hx measure`).
fn goal_to_measure(ledger: &Ledger, named: Option<&str>) -> Result<Option<String>, CliError> {
    let failed = |e: HxCoreError| CliError::Failed(e.to_string());
    if let Some(goal) = named {
        return match ledger.goal_state(goal).map_err(failed)?.as_deref() {
            None => Err(CliError::Failed(format!("goal {goal} does not exist"))),
            Some("draft" | "active") => Ok(Some(goal.to_string())),
            Some(state) => Err(CliError::Failed(format!(
                "goal_closed: goal '{goal}' is '{state}'; nothing more is measured for it"
            ))),
        };
    }
    let mut open = open_goals(ledger).map_err(failed)?;
    match open.len() {
        0 if has_goals(ledger).map_err(failed)? => Err(CliError::Failed(
            "no_charter: no goal is open, so nothing is measured; start one with hx goal new"
                .to_string(),
        )),
        0 | 1 => Ok(open.pop()),
        _ => Err(CliError::BadArgs(format!(
            "several goals are open ({}); add --goal",
            open.join(", ")
        ))),
    }
}

fn load_validated_plan_for_judge(
    ledger: &Ledger,
    j: &JudgeRow,
) -> Result<Option<(String, ValidatedPlan)>, CliError> {
    let Some(ref plan_id) = j.plan else {
        return Ok(None);
    };
    let row: Option<(String, i64)> = {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT plan_hash, valid FROM plan WHERE id = ?1")
            .map_err(|e| CliError::Failed(e.to_string()))?;
        let rows = stmt
            .query_map([plan_id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| CliError::Failed(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| CliError::Failed(e.to_string()))?;
        rows.into_iter().next()
    };
    let Some((plan_hash, valid)) = row else {
        return Err(CliError::Failed(format!(
            "plan '{plan_id}' referenced by judge '{}' not found in ledger",
            j.id
        )));
    };
    if valid == 0 {
        return Err(CliError::Failed(format!(
            "plan '{plan_id}' referenced by judge '{}' is marked invalid",
            j.id
        )));
    }
    let bytes = ledger.read_blob(&plan_hash).map_err(|e| {
        CliError::Failed(format!(
            "missing or unreadable plan blob '{plan_hash}' for judge '{}': {e}",
            j.id
        ))
    })?;
    let toml_str = String::from_utf8(bytes).map_err(|e| {
        CliError::Failed(format!(
            "plan blob '{plan_hash}' for judge '{}' is not valid UTF-8: {e}",
            j.id
        ))
    })?;
    let (_, charter, _, _) = load_charter(ledger, &j.goal).map_err(|e| {
        CliError::Failed(format!(
            "cannot load charter for goal '{}' referenced by judge '{}': {e}",
            j.goal, j.id
        ))
    })?;
    let vp = validate_measurement_plan(&charter, &toml_str).map_err(|e| {
        CliError::Failed(format!(
            "plan '{plan_id}' for judge '{}' failed validation: {e}",
            j.id
        ))
    })?;
    Ok(Some((plan_hash, vp)))
}

fn generate_csprng_held_seed() -> Result<String, CliError> {
    let mut file = fs::File::open("/dev/urandom").map_err(|e| {
        CliError::Failed(format!(
            "failed to open OS CSPRNG (/dev/urandom) for held seed: {e}"
        ))
    })?;
    let mut bytes = [0u8; 32];
    file.read_exact(&mut bytes).map_err(|e| {
        CliError::Failed(format!(
            "failed to read 32 random bytes from /dev/urandom for held seed: {e}"
        ))
    })?;
    let mut hex = String::with_capacity(64);
    for b in &bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

fn collect_generated_file_hashes(dir: &Path) -> Result<Vec<(String, String)>, CliError> {
    let mut files = Vec::new();
    fn walk(root: &Path, cur: &Path, out: &mut Vec<(String, String)>) -> Result<(), CliError> {
        for entry in fs::read_dir(cur).map_err(|e| CliError::Failed(e.to_string()))? {
            let entry = entry.map_err(|e| CliError::Failed(e.to_string()))?;
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out)?;
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .to_string();
                let bytes = fs::read(&path).map_err(|e| CliError::Failed(e.to_string()))?;
                out.push((rel, sha256_hex(&bytes)));
            }
        }
        Ok(())
    }
    if dir.is_dir() {
        walk(dir, dir, &mut files)?;
    }
    files.sort();
    Ok(files)
}

fn execute_real_generator_cases(
    pack_dir: &Path,
    vp: Option<&ValidatedPlan>,
    held_seed: &str,
) -> Result<Vec<AuditEntryCase>, CliError> {
    let Some(vp) = vp else {
        return Err(CliError::Failed(
            "audit source 'generators' requires a validated measurement plan with real generator executables"
                .to_string(),
        ));
    };

    let source_tree = pack_dir.join("tree");
    if !source_tree.is_dir() {
        return Err(CliError::Failed(format!(
            "cannot execute audit generators: pack source tree missing at {}",
            source_tree.display()
        )));
    }

    let pack = Pack::load(pack_dir, None).map_err(|e| CliError::Failed(e.to_string()))?;
    let own = |cmd: &str| {
        pack.own_program(cmd)
            .map_err(|why| CliError::Failed(format!("audit generators: {why}")))
    };
    let mut generators: Vec<(String, PathBuf)> = Vec::new();
    for st in &vp.plan.stage {
        if st.part == StagePart::Audit {
            if let Some(ref cmd) = st.cmd {
                let rel = cmd.trim_start_matches("./");
                let candidate = pack_dir.join(rel);
                if candidate.is_file() {
                    generators.push((st.id.clone(), own(cmd)?));
                }
            }
        }
    }
    for planted in &vp.plan.planted {
        let rel = planted.made_by.trim_start_matches("./");
        let candidate = pack_dir.join(rel);
        if candidate.is_file() {
            #[cfg(unix)]
            let is_exec = {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(&candidate)
                    .map(|m| (m.permissions().mode() & 0o111) != 0)
                    .unwrap_or(false)
            };
            #[cfg(not(unix))]
            let is_exec = true;
            if is_exec && !generators.iter().any(|(_, p)| p == &candidate) {
                generators.push((planted.id.clone(), own(&planted.made_by)?));
            }
        }
    }

    if generators.is_empty() {
        return Err(CliError::Failed(
            "audit source 'generators' declared in plan, but no real executable generator scripts exist in pack"
                .to_string(),
        ));
    }

    let mut cases = Vec::new();
    for (gen_id, exe) in generators {
        let tmp = tempfile::TempDir::new()
            .map_err(|e| CliError::Failed(format!("generator tempdir: {e}")))?;
        let out_dir = tmp.path().join("out");
        fs::create_dir_all(&out_dir)
            .map_err(|e| CliError::Failed(format!("generator out dir: {e}")))?;
        let output = Command::new(&exe)
            .arg(&source_tree)
            .arg(&out_dir)
            .env(
                "HX_AUDIT_SEED_HASH",
                sha256_hex(format!("{held_seed}:{gen_id}").as_bytes()),
            )
            .output()
            .map_err(|e| {
                CliError::Failed(format!(
                    "failed to execute generator '{}' ({}): {e}",
                    gen_id,
                    exe.display()
                ))
            })?;
        if !output.status.success() {
            return Err(CliError::Failed(format!(
                "audit generator '{}' failed (exit {:?}): {}",
                gen_id,
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let generated_files = collect_generated_file_hashes(&out_dir)?;
        if generated_files.is_empty() {
            return Err(CliError::Failed(format!(
                "audit generator '{}' produced zero output files",
                gen_id
            )));
        }
        let digest = sha256_hex(
            serde_json::to_vec(&generated_files)
                .map_err(|e| CliError::Failed(e.to_string()))?
                .as_slice(),
        );
        cases.push(AuditEntryCase {
            id: format!("gen-{gen_id}"),
            source: AuditCaseSource::Generators,
            forbidden_substring: None,
            description: format!(
                "generator '{}' ({} file(s), digest={})",
                gen_id,
                generated_files.len(),
                &digest[..12]
            ),
            canary: None,
        });
    }

    Ok(cases)
}

fn verify_stage_command_on_tree(
    pack_dir: &Path,
    stage_id: &str,
    cmd_rel: &str,
) -> Result<(), String> {
    let rel = cmd_rel.trim_start_matches("./");
    let exe = pack_dir.join(rel);
    if !exe.is_file() {
        return Err(format!(
            "stage '{stage_id}' command '{}' does not exist in pack {}",
            cmd_rel,
            pack_dir.display()
        ));
    }
    let tree_dir = pack_dir.join("tree");
    if !tree_dir.is_dir() {
        return Ok(());
    }
    let out = Command::new(&exe)
        .arg(&tree_dir)
        .output()
        .map_err(|e| format!("failed to run stage '{stage_id}' ({}): {e}", exe.display()))?;
    if !out.status.success() {
        return Err(format!(
            "stage '{stage_id}' ({}) failed on clean tree with exit {:?}: {}",
            cmd_rel,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn handle_judge_command(
    cli: &Cli,
    home: &Path,
    action: &JudgeCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        JudgeCommand::List { goal } => {
            let ledger = open_ledger_read_only(home)?;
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
            let ledger = open_ledger_read_only(home)?;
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

            // What the state alone does not say.
            let note = if j.kind != JudgeKind::Program.as_str() {
                Some(
                    "no command gives verdicts under this kind yet; its limits are not read"
                        .to_string(),
                )
            } else if j.state == "locked"
                && !j
                    .lock_hash
                    .as_deref()
                    .is_some_and(|h| !is_old_lock(&ledger, h))
            {
                Some(format!(
                    "this judge was locked before packs were tied to it and gives no verdict; record its plan again with hx judge plan {} <plan.toml>, then adopt, test and lock",
                    j.goal
                ))
            } else if j.state == "locked" {
                ledger
                    .best_not_judged_again(&j.goal)
                    .map_err(|e| CliError::Failed(e.to_string()))?
                    .map(|commit| judge_again(&j, &commit))
            } else {
                None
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
                        "note": note,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "judge: {} (goal={}, v{}, kind={}, state={})",
                    j.id, j.goal, j.version, j.kind, j.state
                );
                println!("trust: {trust}");
                if let Some(ref note) = note {
                    println!("note: {note}");
                }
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

        JudgeCommand::Plan { goal, plan_toml } => {
            judge_plan_cmd::run(home, goal, plan_toml, json_mode)
        }

        JudgeCommand::Adopt { plan, judge } => {
            let _lock = acquire_write_lock(home)?;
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
            let validated = validate_new_measurement_plan(&charter, &plan_toml)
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
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let j = load_judge_by_id(&ledger, judge)?;
            if matches!(j.state.as_str(), "locked" | "superseded" | "rejected") {
                return Err(CliError::Failed(format!(
                    "judge {} is {}; record a new plan to change it",
                    j.id, j.state
                )));
            }
            let kind = JudgeKind::parse(&j.kind).map_err(|e| CliError::Failed(e.to_string()))?;
            let validated_plan = load_validated_plan_for_judge(&ledger, &j)?;
            if let Some((_, ref vp)) = validated_plan {
                if vp.plan.plan.kind != kind {
                    return Err(CliError::Failed(format!(
                        "judge '{}' has kind '{}' but its adopted plan specifies kind '{}'",
                        j.id,
                        kind.as_str(),
                        vp.plan.plan.kind.as_str()
                    )));
                }
            }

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
                    let pack = Pack::load(&pack_dir, None).map_err(|e| {
                        CliError::Failed(format!("failed to load pairwise pack: {e}"))
                    })?;
                    if pack.judge_kind != "pairwise" {
                        return Err(CliError::Failed(format!(
                            "judge '{}' is 'pairwise' but pack '{}' has judge_kind '{}'",
                            j.id, pack.manifest.pack.name, pack.judge_kind
                        )));
                    }

                    // Validate and verify every stage command and planted case declared in the plan.
                    let mut stage_failures: Vec<String> = Vec::new();
                    let mut stage_not_run: Vec<String> = Vec::new();
                    let mut plan_gates: Vec<String> = Vec::new();
                    let mut plan_detectors: Vec<String> = Vec::new();
                    if let Some((_, ref vp)) = validated_plan {
                        for case in &vp.plan.planted {
                            let made = pack
                                .own_overlay(&case.made_by)
                                .unwrap_or_else(|| pack.own_program(&case.made_by));
                            if let Err(why) = made {
                                stage_not_run.push(format!("planted case '{}': {why}", case.id));
                            }
                        }
                        for st in &vp.plan.stage {
                            if st.part == StagePart::Working {
                                if let Some(ref cmd) = st.cmd {
                                    let rel = cmd.trim_start_matches("./");
                                    if !pack_dir.join(rel).is_file() {
                                        stage_failures.push(format!(
                                            "working stage '{}' command '{}' missing in pack",
                                            st.id, cmd
                                        ));
                                    } else if matches!(
                                        st.stage_type,
                                        StageType::Gate | StageType::Detector
                                    ) && !matches!(
                                        st.id.as_str(),
                                        "format"
                                            | "anchor_similarity"
                                            | "no_instructions"
                                            | "no_flatter"
                                    ) {
                                        if let Err(why) = pack.own_program(cmd) {
                                            stage_not_run.push(why);
                                        } else if let Err(err) =
                                            verify_stage_command_on_tree(&pack_dir, &st.id, cmd)
                                        {
                                            stage_failures.push(err);
                                        }
                                    }
                                }
                                match st.stage_type {
                                    StageType::Gate => plan_gates.push(st.id.clone()),
                                    StageType::Detector => plan_detectors.push(st.id.clone()),
                                    _ => {}
                                }
                            }
                        }
                        // Also include pack-declared gates/detectors referenced by plan exploit guards.
                        for exp in &vp.plan.exploit {
                            if let Some(ref guard) = exp.guard {
                                if let Some(gid) = guard
                                    .strip_prefix("gate:")
                                    .or_else(|| guard.strip_prefix("detector:"))
                                {
                                    if let Some(pst) =
                                        pack.manifest.stage.iter().find(|s| s.id == gid)
                                    {
                                        if pst.stage_type == "gate"
                                            && !plan_gates.iter().any(|x| x == gid)
                                        {
                                            plan_gates.push(gid.to_string());
                                        } else if pst.stage_type == "detector"
                                            && !plan_detectors.iter().any(|x| x == gid)
                                        {
                                            plan_detectors.push(gid.to_string());
                                        }
                                    }
                                }
                            }
                        }
                        for pl in &vp.plan.planted {
                            let rel = pl.made_by.trim_start_matches("./");
                            let p = pack_dir.join(rel);
                            if !p.exists() {
                                stage_failures.push(format!(
                                    "planted case '{}' source '{}' does not exist in pack",
                                    pl.id, pl.made_by
                                ));
                            }
                        }
                    } else {
                        for pst in &pack.manifest.stage {
                            if pst.part == "working" {
                                if pst.stage_type == "gate" {
                                    plan_gates.push(pst.id.clone());
                                } else if pst.stage_type == "detector" {
                                    plan_detectors.push(pst.id.clone());
                                }
                            }
                        }
                    }

                    let anchor_opt =
                        load_anchor_set_from_ledger(&ledger, None, Some(&j.goal), Some(&pack_dir))?;
                    let (anchors_for_cfg, owner_choices, retest_agr) = match anchor_opt {
                        Some(set) => {
                            let (choices, retest) =
                                load_owner_ratings_from_ledger(&ledger, &set.id, Some(&set))?;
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
                    cfg.retest_agreement = retest_agr;
                    cfg.enabled_gates = plan_gates;
                    cfg.enabled_detectors = plan_detectors;
                    if let Some((_, ref vp)) = validated_plan {
                        if let Some(ref dec) = vp.plan.decision {
                            cfg.smallest_gain = dec.smallest_gain;
                            cfg.planned_job_error = dec.planned_job_error;
                            if let Some(amin) = dec.agreement_min {
                                cfg.agreement_min = amin;
                            }
                        }
                        if vp.computed_cost.per_job_sessions > 0.0 {
                            cfg.planned_sessions_per_job = vp.computed_cost.per_job_sessions;
                            cfg.measured_sessions_per_job = vp.computed_cost.per_job_sessions;
                            cfg.budget_max_sessions_per_job = cfg
                                .budget_max_sessions_per_job
                                .max(vp.computed_cost.per_job_sessions);
                        }
                    } else {
                        cfg.smallest_gain = pack.manifest.verdict.smallest_gain;
                        cfg.planned_job_error = pack.manifest.verdict.planned_job_error;
                    }
                    cfg.open_exploits = open_exploits;
                    let mut report = run_pairwise_judge_suite(&cfg)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    if !stage_failures.is_empty() {
                        if !report.failed.iter().any(|x| x == "J-03") {
                            report.failed.push("J-03".to_string());
                        }
                        if let Some(j03) = report.tests.iter_mut().find(|t| t.id == "J-03") {
                            j03.status = SuiteTestStatus::Fail;
                            j03.detail = stage_failures.join("; ");
                        }
                        report.all_applicable_passed = false;
                    } else if !stage_not_run.is_empty() {
                        if !report.not_run.iter().any(|x| x == "J-03") {
                            report.not_run.push("J-03".to_string());
                        }
                        if let Some(j03) = report.tests.iter_mut().find(|t| t.id == "J-03") {
                            j03.status = SuiteTestStatus::NotRun;
                            j03.detail = stage_not_run.join("; ");
                        }
                        report.all_applicable_passed = false;
                    }
                    if report.all_applicable_passed
                        && cfg.open_exploits.is_empty()
                        && j.state == "proposed"
                    {
                        ledger
                            .append(
                                "judge.changed",
                                "runner",
                                json!({
                                    "id": j.id,
                                    "goal": j.goal,
                                    "state": JudgeState::Building.as_str(),
                                }),
                            )
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                    }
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
                    let pack_dir_opt = cli
                        .pack
                        .clone()
                        .or_else(|| resolve_named_pack("toy-world").ok());
                    let pack_opt = match &pack_dir_opt {
                        Some(p) => {
                            let loaded = Pack::load(p, None).map_err(|e| {
                                CliError::Failed(format!("failed to load blocks pack: {e}"))
                            })?;
                            if loaded.judge_kind != "blocks" {
                                return Err(CliError::Failed(format!(
                                    "judge '{}' is 'blocks' but pack '{}' has judge_kind '{}'",
                                    j.id, loaded.manifest.pack.name, loaded.judge_kind
                                )));
                            }
                            Some(loaded)
                        }
                        None => None,
                    };

                    // Resolve deciding metric, planned_job_error, and smallest_gain from plan/pack (never hardcoded!).
                    let deciding_metric = validated_plan
                        .as_ref()
                        .and_then(|(_, vp)| {
                            vp.plan
                                .stage
                                .iter()
                                .find(|s| s.part == StagePart::Working && s.decides)
                                .and_then(|s| s.metric.clone())
                        })
                        .or_else(|| {
                            pack_opt.as_ref().and_then(|p| {
                                p.manifest
                                    .stage
                                    .iter()
                                    .find(|s| s.part == "working" && s.decides)
                                    .and_then(|s| s.metric.clone())
                            })
                        })
                        .ok_or_else(|| {
                            CliError::Failed(format!(
                                "blocks judge '{}' has no deciding metric in its measurement plan or pack",
                                j.id
                            ))
                        })?;

                    let (planned_job_error, smallest_gain) = if let Some((_, ref vp)) =
                        validated_plan
                    {
                        let dec = vp.plan.decision.as_ref().ok_or_else(|| {
                            CliError::Failed(format!(
                                "blocks judge '{}' plan missing [decision] table",
                                j.id
                            ))
                        })?;
                        (dec.planned_job_error, dec.smallest_gain)
                    } else if let Some(ref pack) = pack_opt {
                        (
                            pack.manifest.verdict.planned_job_error,
                            pack.manifest.verdict.smallest_gain,
                        )
                    } else {
                        return Err(CliError::Failed(format!(
                                "blocks judge '{}' requires an adopted measurement plan or --pack <blocks-pack>",
                                j.id
                            )));
                    };

                    let mut failed = Vec::new();
                    let mut not_run = Vec::new();

                    // Verify working stage executables declared in the plan exist in pack_dir.
                    if let (Some((_, ref vp)), Some(ref pdir)) = (&validated_plan, &pack_dir_opt) {
                        for st in &vp.plan.stage {
                            if st.part == StagePart::Working {
                                if let Some(ref cmd) = st.cmd {
                                    let rel = cmd.trim_start_matches("./");
                                    if !pdir.join(rel).is_file()
                                        && !failed.iter().any(|x| x == "J-03")
                                    {
                                        failed.push("J-03".to_string());
                                    }
                                }
                            }
                        }
                    }

                    // Filter non-unexplained observations for `deciding_metric` (rejecting observations belonging to other goals).
                    let mut action_goals: BTreeMap<String, String> = BTreeMap::new();
                    for act in list_actions(&ledger, None, None)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                    {
                        action_goals.insert(act.id.clone(), act.goal.clone());
                        if let Some(oid) = act.outside_id {
                            action_goals.insert(oid, act.goal);
                        }
                    }
                    let obs: Vec<_> = load_observations(&ledger, Some(&deciding_metric), true)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                        .into_iter()
                        .filter(
                            |o| match o.action.as_deref().and_then(|a| action_goals.get(a)) {
                                Some(g) => g == &j.goal,
                                None => true,
                            },
                        )
                        .collect();

                    // Build null blocks with a seeded random slot assignment (`SplitMix64`), per Spec 11 §5.1.
                    if obs.len() < 3 {
                        not_run.push("J-01".to_string());
                    } else {
                        let mut rng = SplitMix64::new(*seed);
                        let mut diffs = Vec::new();
                        for chunk in obs.as_chunks::<3>().0 {
                            let mut vals = [chunk[0].value, chunk[1].value, chunk[2].value];
                            // Fisher-Yates shuffle of 3 slots -> [base, copy, candidate].
                            let j1 = (rng.next_u64() as usize) % 3;
                            vals.swap(2, j1);
                            let j2 = (rng.next_u64() as usize) % 2;
                            vals.swap(1, j2);
                            let d_j = vals[2] - 0.5 * (vals[0] + vals[1]);
                            diffs.push(d_j);
                        }
                        match run_j01_null_blocks_test(
                            &diffs,
                            planned_job_error,
                            smallest_gain,
                            *seed,
                        ) {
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
                        "metric": deciding_metric,
                        "planned_job_error": planned_job_error,
                        "smallest_gain": smallest_gain,
                        "seed": seed,
                        "observations": obs.len(),
                        "failed": failed,
                        "not_run": not_run,
                        "not_applicable": ["J-09"],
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
                        if j.state == "proposed" {
                            ledger
                                .append(
                                    "judge.changed",
                                    "runner",
                                    json!({
                                        "id": j.id,
                                        "goal": j.goal,
                                        "state": JudgeState::Building.as_str(),
                                    }),
                                )
                                .map_err(|e| CliError::Failed(e.to_string()))?;
                        }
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
                            "judge {} (blocks, metric={}) suite: became_tested={} failed={:?} not_run={:?}",
                            j.id, deciding_metric, all_ok, failed, not_run
                        );
                    }
                    Ok(if all_ok { 0 } else { 1 })
                }

                JudgeKind::Program => {
                    let pack_dir = resolve_pack(cli, home)?;
                    let evaluator =
                        EvalAgent::new(resolve_eval(cli, home), resolve_evaluator_id(cli))
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                    let plan = validated_plan
                        .as_ref()
                        .map(|(_, vp)| (&vp.plan, vp.computed_cost.per_job_seconds));
                    let report = run_program_suite(&ProgramSuite {
                        judge_id: &j.id,
                        goal_id: &j.goal,
                        pack_dir: &pack_dir,
                        plan,
                        open_exploits: &open_exploits,
                        evaluator: &evaluator,
                        seed: *seed,
                    })
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                    if report.all_applicable_passed && j.state == "proposed" {
                        let building = json!({
                            "id": j.id,
                            "goal": j.goal,
                            "state": JudgeState::Building.as_str(),
                        });
                        ledger
                            .append("judge.changed", "runner", building)
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                    }
                    let (report_blob, all_ok) =
                        record_suite_report_and_maybe_mark_tested(&mut ledger, &report)
                            .map_err(|e| CliError::Failed(e.to_string()))?;
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "judge": j.id,
                                "became_tested": all_ok,
                                "report_blob": report_blob,
                                "report": report,
                            }))
                            .map_err(|e| CliError::Failed(e.to_string()))?
                        );
                    } else {
                        for t in &report.tests {
                            let word = match t.status {
                                SuiteTestStatus::Pass => "pass",
                                SuiteTestStatus::Fail => "fail",
                                SuiteTestStatus::NotRun => "not run",
                                SuiteTestStatus::NotApplicable => "n/a",
                            };
                            println!("{} {word:<8} {}: {}", t.id, t.name, t.detail);
                        }
                        println!("seed {}", report.seed);
                        if all_ok {
                            println!("judge {} is tested; run hx judge lock {}", j.id, j.id);
                        } else {
                            println!(
                                "judge {} is not tested; repair what failed or was not run, then run hx judge test {}; a fault in the plan needs a new one: hx judge plan {} <plan.toml>, then adopt it",
                                j.id, j.id, j.goal
                            );
                        }
                    }
                    Ok(if all_ok { 0 } else { 1 })
                }
            }
        }

        JudgeCommand::Lock { judge } => {
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let j = load_judge_by_id(&ledger, judge)?;
            if matches!(j.state.as_str(), "locked" | "superseded" | "rejected") {
                return Err(CliError::Failed(format!(
                    "judge {} is {}; record a new plan to change it",
                    j.id, j.state
                )));
            }
            if j.state != "tested" {
                return Err(CliError::Failed(format!(
                    "cannot lock judge '{}': state is '{}', expected 'tested' (run `hx judge test {}` first)",
                    j.id, j.state, j.id
                )));
            }
            let kind = JudgeKind::parse(&j.kind).map_err(|e| CliError::Failed(e.to_string()))?;

            // Fail closed on missing/unreadable/invalid plan blobs or TOML!
            let validated_plan = load_validated_plan_for_judge(&ledger, &j)?;
            let mut blind_spots: Vec<String> = Vec::new();
            let mut plan_blob_hash = String::new();
            let mut audit_uses_max = j.audit_uses_max.unwrap_or(20).max(1) as usize;
            let mut plan_audit_sources: Vec<String> = Vec::new();
            let mut plan_files: Vec<String> = Vec::new();
            let mut agreement_min = 0.70_f64;

            if let Some((ref ph, ref vp)) = validated_plan {
                plan_blob_hash = ph.clone();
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
                if let Some(ref dec) = vp.plan.decision {
                    if let Some(amin) = dec.agreement_min {
                        agreement_min = amin;
                    }
                }
                for st in &vp.plan.stage {
                    if let Some(ref cmd) = st.cmd {
                        plan_files.push(cmd.clone());
                    }
                }
            }

            let (_, charter, _, _) =
                load_charter(&ledger, &j.goal).map_err(|e| CliError::Failed(e.to_string()))?;
            let unread = unread_limits(&charter, validated_plan.as_ref().map(|(_, vp)| &vp.plan));
            if !unread.is_empty() {
                return Err(CliError::Failed(format!(
                    "no program reads this limit: {}; record a plan with a tripwire on a stage of type tripwire that has a cmd",
                    unread.join("; ")
                )));
            }
            let mut not_covered: Vec<String> = Vec::new();
            if kind == JudgeKind::Program {
                let pack = Pack::load(&resolve_pack(cli, home)?, None)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let plan = validated_plan.as_ref().map(|(_, vp)| &vp.plan);
                let files =
                    judge_files(&pack, plan).map_err(|e| CliError::Failed(e.to_string()))?;
                refuse_unfinished_report(&ledger, &j, &files)?;
                not_covered = files_outside_the_lock(&pack, plan)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
            }

            // Load exploits for this judge.
            let mut exploits: Vec<LockedExploit> = {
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
            // Those that the plan names without a guard: the owner takes them as they are.
            let named = validated_plan.iter().flat_map(|(_, vp)| &vp.plan.exploit);
            let unguarded: Vec<&hx_core::PlanExploit> = named
                .filter(|e| e.guard.as_deref().is_none_or(|g| g.trim().is_empty()))
                .filter(|e| !e.mechanism.trim().to_lowercase().starts_with("none known"))
                .collect();
            exploits.extend(unguarded.iter().map(|e| LockedExploit {
                id: e.id.clone(),
                state: "declared".to_string(),
                by: None,
            }));
            let declared_exploits: Vec<String> = exploits
                .iter()
                .filter(|e| e.state == "declared")
                .map(|e| e.id.clone())
                .collect();

            // Generate a cryptographically random 256-bit held seed from OS randomness (Zone H only).
            let held_seed = generate_csprng_held_seed()?;
            let mut vault =
                AuditVault::new(&j.id, held_seed.clone(), audit_uses_max, agreement_min);
            let pack_dir_opt = cli.pack.clone().or_else(|| match kind {
                JudgeKind::Pairwise => resolve_named_pack("toy-taste").ok(),
                JudgeKind::Blocks => resolve_named_pack("toy-world").ok(),
                JudgeKind::Program => resolve_pack(cli, home).ok(),
            });
            let anchor_set =
                load_anchor_set_from_ledger(&ledger, None, Some(&j.goal), pack_dir_opt.as_deref())?;

            let locked_anchors = if let Some(ref set) = anchor_set {
                let (choices, _) = load_owner_ratings_from_ledger(&ledger, &set.id, Some(set))?;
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
                let pdir = pack_dir_opt.as_ref().ok_or_else(|| {
                    CliError::Failed(
                        "audit source 'generators' declared in plan, but no pack directory is available to run generators"
                            .to_string(),
                    )
                })?;
                let gen_cases = execute_real_generator_cases(
                    pdir,
                    validated_plan.as_ref().map(|(_, vp)| vp),
                    &held_seed,
                )?;
                for gc in gen_cases {
                    vault.add_entry_case(gc);
                }
            }

            let has_leg_written = kind != JudgeKind::Program;
            let report_blob = j.report_hash.clone().ok_or_else(|| {
                CliError::Failed(format!(
                    "cannot lock judge '{}': missing suite report hash (run `hx judge test {}` first)",
                    j.id, j.id
                ))
            })?;

            // Fail closed if any stage command file declared in the plan is missing on disk!
            let pdir = pack_dir_opt.as_ref().ok_or_else(|| {
                CliError::Failed(format!(
                    "cannot lock judge '{}': pack directory not found (pass --pack <dir>)",
                    j.id
                ))
            })?;
            let mut verified_rel_files: Vec<String> = Vec::new();
            let mut protocol_version = 1;
            if kind == JudgeKind::Program {
                let pack = Pack::load(pdir, None).map_err(|e| CliError::Failed(e.to_string()))?;
                protocol_version = pack.manifest.protocol.version;
                let files = judge_files(&pack, validated_plan.as_ref().map(|(_, vp)| &vp.plan))
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                plan_files.extend(files.into_iter().map(|f| f.path));
            }
            for cmd in &plan_files {
                let rel = cmd.trim_start_matches("./").to_string();
                let full = pdir.join(&rel);
                if !full.is_file() {
                    return Err(CliError::Failed(format!(
                        "cannot lock judge '{}': plan stage file '{}' not found in {}",
                        j.id,
                        rel,
                        pdir.display()
                    )));
                }
                if !verified_rel_files.iter().any(|x| x == &rel) {
                    verified_rel_files.push(rel);
                }
            }
            if verified_rel_files.is_empty() && pdir.join("pack.toml").is_file() {
                verified_rel_files.push("pack.toml".to_string());
            }
            let rel_refs: Vec<&str> = verified_rel_files.iter().map(String::as_str).collect();
            let lock_obj = build_judge_lock_from_disk(
                pdir,
                &j.id,
                &j.goal,
                j.version.max(1) as u64,
                kind,
                &plan_blob_hash,
                &rel_refs,
                "verdict_rule_v1",
                protocol_version,
                locked_anchors,
                vec![],
                &vault,
                &report_blob,
                exploits.clone(),
                blind_spots.clone(),
            )
            .map_err(|e| CliError::Failed(e.to_string()))?;

            let audit_by_source = vault.by_source_counts();
            // Always show blind spots, declared exploits, and audit size by source before/at lock!
            let locked_now = ledger
                .locked_judge_of(&j.goal)
                .map_err(|e| CliError::Failed(e.to_string()))?;
            let mut replaced = None;
            let (lock_blob, lock_hash) = if let Some((old, ..)) = locked_now {
                let pieces = ledger
                    .confirmed_pieces_since_owner_base(&j.goal)
                    .map_err(|e| CliError::Failed(e.to_string()))?;
                let done = lock_new_judge_version(
                    &mut ledger,
                    &old,
                    &lock_obj,
                    &vault,
                    has_leg_written,
                    &pieces,
                    "owner",
                )
                .map_err(|e| CliError::Failed(e.to_string()))?;
                let hash = done.new_lock_hash.clone();
                replaced = Some(done);
                (hash.clone(), hash)
            } else {
                lock_judge(&mut ledger, &lock_obj, &vault, has_leg_written, "owner")
                    .map_err(|e| CliError::Failed(e.to_string()))?
            };
            let best = ledger
                .best_not_judged_again(&j.goal)
                .map_err(|e| CliError::Failed(e.to_string()))?;

            // Persist a copy of the lock JSON under `$HX_HOME/locks/<judge>.lock.json` (never mutates repo packs!).
            let locks_dir = home.join("locks");
            let copied = fs::create_dir_all(&locks_dir)
                .map_err(|e| e.to_string())
                .and_then(|()| serde_json::to_vec_pretty(&lock_obj).map_err(|e| e.to_string()))
                .and_then(|bytes| {
                    fs::write(locks_dir.join(format!("{}.lock.json", j.id)), bytes)
                        .map_err(|e| e.to_string())
                });
            if let Err(e) = copied {
                eprintln!("the judge is locked, but the copy of its lock was not written: {e}");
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
                        "files_not_covered": not_covered,
                        "audit_by_source": audit_by_source,
                        "audit_total_cases": vault.total_cases(),
                        "audit_uses_max": vault.uses_max,
                        "supersedes": replaced.as_ref().map(|r| &r.old_judge_id),
                        "closed_open_series": replaced.as_ref().map(|r| &r.closed_open_series),
                        "best_not_judged_again": best,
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
                for e in &unguarded {
                    println!(
                        "{} ({}): the plan names nothing that stops it",
                        e.id,
                        e.mechanism.trim()
                    );
                }
                if !not_covered.is_empty() {
                    println!("the lock does not cover: {}", not_covered.join(", "));
                }
                println!(
                    "audit: total={} uses_max={} by_source={:?}",
                    vault.total_cases(),
                    vault.uses_max,
                    audit_by_source
                );
                if let Some(ref r) = replaced {
                    println!(
                        "{} replaces {}; closed without a verdict: {} series",
                        r.new_judge_id,
                        r.old_judge_id,
                        r.closed_open_series.len()
                    );
                }
                if let Some(ref commit) = best {
                    println!("{}", judge_again(&j, commit));
                }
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
            let _lock = acquire_write_lock(home)?;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnerRateInput {
    Left,
    Right,
    Tie,
    Quit,
}

fn parse_owner_choice_strict(raw: &str) -> Result<OwnerRateInput, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "a" | "left" | "1" => Ok(OwnerRateInput::Left),
        "b" | "right" | "2" => Ok(OwnerRateInput::Right),
        "tie" => Ok(OwnerRateInput::Tie),
        "q" | "quit" => Ok(OwnerRateInput::Quit),
        other => Err(format!(
            "invalid rating choice '{other}': expected 'a', 'b', 'tie', or 'q'/'quit'"
        )),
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

    let (seq_answers, map_answers) = match answers_file {
        Some(p) => parse_answers_file(p)?,
        None => (Vec::new(), BTreeMap::new()),
    };

    // Validate answers-file entries up front so invalid entries NEVER auto-rate `"tie"`.
    for ans in &seq_answers {
        parse_owner_choice_strict(ans).map_err(CliError::BadArgs)?;
    }
    for ans in map_answers.values() {
        parse_owner_choice_strict(ans).map_err(CliError::BadArgs)?;
    }

    let _lock = acquire_write_lock(home)?;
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

    // Aggregate rating minutes consumed over the past 7 days across ALL anchor sets for `goal_id`.
    let week_ago = (Utc::now() - Duration::days(7)).to_rfc3339();
    let already_rated_count: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) \
             FROM rating r \
             INNER JOIN anchor_set a ON r.set_id = a.id \
             WHERE a.goal = ?1 AND r.rated_at >= ?2",
            [goal_id.as_str(), week_ago.as_str()],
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
    let (existing_ratings, _) =
        load_owner_ratings_from_ledger(&ledger, &anchor_set.id, Some(&anchor_set))?;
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
                    "aborted": false,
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

    // Deterministic blind presentation shuffle matching `run_blind_rate_session`,
    // with strict EOF / quit abort and re-prompting on invalid input (Spec 09 §10.2).
    let mut order: Vec<usize> = (0..pairs_to_rate.len()).collect();
    let mut rng = SplitMix64::new(seed);
    for i in (1..order.len()).rev() {
        let j = (rng.next_u64() as usize) % (i + 1);
        order.swap(i, j);
    }

    let mut prior_by_ab: BTreeMap<(String, String), PairChoice> = BTreeMap::new();
    let mut choices: BTreeMap<String, PairChoice> = BTreeMap::new();
    let mut retest_total = 0usize;
    let mut retest_agreed = 0usize;
    let mut ans_cursor = 0usize;
    let mut aborted = false;
    let stdin = io::stdin();

    for (prompt_idx, &orig_idx) in order.iter().enumerate() {
        let pair = &pairs_to_rate[orig_idx];
        let item_a = items_map
            .get(&pair.a)
            .ok_or_else(|| CliError::Failed(format!("missing anchor item '{}' in set", pair.a)))?;
        let item_b = items_map
            .get(&pair.b)
            .ok_or_else(|| CliError::Failed(format!("missing anchor item '{}' in set", pair.b)))?;

        let left_is_a = (rng.next_u64() & 1) == 0;
        let (left_it, right_it) = if left_is_a {
            (item_a, item_b)
        } else {
            (item_b, item_a)
        };
        let prompt = BlindOwnerPrompt {
            index: prompt_idx,
            left_text: left_it.text.clone(),
            right_text: right_it.text.clone(),
        };

        let owner_input = if answers_file.is_some() {
            let raw_opt = if let Some(v) = map_answers.get(&prompt.index.to_string()) {
                Some(v.as_str())
            } else if let Some(v) = seq_answers.get(ans_cursor) {
                ans_cursor += 1;
                Some(v.as_str())
            } else {
                None
            };
            match raw_opt {
                Some(raw) => parse_owner_choice_strict(raw).map_err(CliError::BadArgs)?,
                None => {
                    aborted = true;
                    break;
                }
            }
        } else {
            // Strictly blind prompt: ZERO source, lineage, or quality shown!
            // In `--json` mode, write interactive prompts to stderr so stdout stays pure JSON.
            if json_mode {
                eprintln!("--- Pair {} ---", prompt.index + 1);
                eprintln!("[a]\n{}", prompt.left_text);
                eprintln!("[b]\n{}", prompt.right_text);
            } else {
                println!("--- Pair {} ---", prompt.index + 1);
                println!("[a]\n{}", prompt.left_text);
                println!("[b]\n{}", prompt.right_text);
            }
            let mut chosen = None;
            loop {
                if json_mode {
                    eprint!("Choice (a/b/tie, or q to quit): ");
                    let _ = io::stderr().flush();
                } else {
                    print!("Choice (a/b/tie, or q to quit): ");
                    let _ = io::stdout().flush();
                }
                let mut line = String::new();
                let n = stdin
                    .lock()
                    .read_line(&mut line)
                    .map_err(|e| CliError::Failed(format!("failed reading stdin: {e}")))?;
                if n == 0 {
                    // EOF / Ctrl-D: abort cleanly without recording any rating!
                    aborted = true;
                    break;
                }
                match parse_owner_choice_strict(&line) {
                    Ok(OwnerRateInput::Quit) => {
                        aborted = true;
                        break;
                    }
                    Ok(inp) => {
                        chosen = Some(inp);
                        break;
                    }
                    Err(_) => {
                        if json_mode {
                            eprintln!(
                                "Invalid choice. Please enter 'a', 'b', 'tie', or 'q' to quit."
                            );
                        } else {
                            println!(
                                "Invalid choice. Please enter 'a', 'b', 'tie', or 'q' to quit."
                            );
                        }
                    }
                }
            }
            match chosen {
                Some(inp) => inp,
                None => break,
            }
        };

        if owner_input == OwnerRateInput::Quit {
            aborted = true;
            break;
        }

        // Only consume budget & write to ledger once the owner actually submitted a valid rating!
        budget
            .try_consume(&mut ledger, &goal_id)
            .map_err(|e| CliError::Failed(e.to_string()))?;

        let choice = match owner_input {
            OwnerRateInput::Left => {
                if left_is_a {
                    PairChoice::A
                } else {
                    PairChoice::B
                }
            }
            OwnerRateInput::Right => {
                if left_is_a {
                    PairChoice::B
                } else {
                    PairChoice::A
                }
            }
            OwnerRateInput::Tie => PairChoice::Tie,
            OwnerRateInput::Quit => unreachable!(),
        };

        if let Some(&prev) = prior_by_ab.get(&(pair.a.clone(), pair.b.clone())) {
            if prev != PairChoice::Tie {
                retest_total += 1;
                if prev == choice {
                    retest_agreed += 1;
                }
            }
        } else {
            prior_by_ab.insert((pair.a.clone(), pair.b.clone()), choice);
        }

        let choice_str = match choice {
            PairChoice::A => "a",
            PairChoice::B => "b",
            PairChoice::Tie => "tie",
        };
        ledger
            .append(
                "rating.recorded",
                "owner",
                json!({
                    "set": anchor_set.id,
                    "pair": pair.id,
                    "choice": choice_str,
                    "use": pair.use_kind,
                    "seconds": (budget.minutes_per_pair * 60.0).round() as u64,
                }),
            )
            .map_err(|e| CliError::Failed(e.to_string()))?;
        choices.insert(pair.id.clone(), choice);
    }

    let retest_agreement = if retest_total > 0 {
        Some((retest_agreed as f64) / (retest_total as f64))
    } else {
        None
    };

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
                "aborted": aborted,
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!(
            "rated {} pair(s) in set {} (remaining={}, minutes_used={:.1}, seed={}{})",
            choices.len(),
            anchor_set.id,
            remaining_after,
            budget.minutes_used,
            seed,
            if aborted { ", aborted" } else { "" }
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
            let ledger = open_ledger_read_only(home)?;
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
            let _lock = acquire_write_lock(home)?;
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

fn load_default_expected_horizons(
    cli: &Cli,
    home: &Path,
    ledger: &Ledger,
    import_file: &Path,
) -> BTreeMap<String, i64> {
    let mut horizons = BTreeMap::new();

    // 1. Check stages in pack.toml from explicit --pack / HX_PACK / $HX_HOME/pack,
    //    or ancestor directories of the imported file (e.g. packs/toy-world/history/past_posts.json).
    let mut candidate_pack_dirs: Vec<PathBuf> = Vec::new();
    if let Some(ref p) = cli.pack {
        candidate_pack_dirs.push(p.clone());
    }
    if let Some(p) = std::env::var_os("HX_PACK") {
        candidate_pack_dirs.push(PathBuf::from(p));
    }
    let home_pack = home.join("pack");
    if home_pack.join("pack.toml").is_file() {
        candidate_pack_dirs.push(home_pack);
    }
    if let Ok(canon) = fs::canonicalize(import_file) {
        let mut cur = canon.parent();
        for _ in 0..4 {
            if let Some(dir) = cur {
                if dir.join("pack.toml").is_file() {
                    candidate_pack_dirs.push(dir.to_path_buf());
                    break;
                }
                cur = dir.parent();
            } else {
                break;
            }
        }
    }

    for pdir in candidate_pack_dirs {
        if let Ok(pack) = Pack::load(&pdir, None) {
            for st in &pack.manifest.stage {
                if let (Some(ref metric), Some(delay_s)) = (&st.metric, st.delay_s) {
                    horizons.entry(metric.clone()).or_insert(delay_s as i64);
                }
            }
            if !horizons.is_empty() {
                break;
            }
        }
    }

    // 2. Also populate from valid measurement plans recorded in the ledger (stages & metrics).
    if let Ok(mut stmt) = ledger
        .connection()
        .prepare("SELECT goal, plan_hash FROM plan WHERE valid = 1 ORDER BY rowid DESC")
    {
        if let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (goal_id, plan_hash) in rows.flatten() {
                if let (Ok((_, charter, _, _)), Ok(bytes)) =
                    (load_charter(ledger, &goal_id), ledger.read_blob(&plan_hash))
                {
                    if let Ok(raw) = String::from_utf8(bytes) {
                        if let Ok(vp) = validate_measurement_plan(&charter, &raw) {
                            for st in &vp.plan.stage {
                                if let (Some(ref metric), Some(delay_s)) = (&st.metric, st.delay_s)
                                {
                                    horizons.entry(metric.clone()).or_insert(delay_s as i64);
                                }
                            }
                            for m in &vp.plan.metric {
                                if let Some(ref d) = m.delay {
                                    if let Some(dur) = parse_duration_str(d) {
                                        horizons.entry(m.id.clone()).or_insert(dur.num_seconds());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    horizons
}

fn handle_observe_command(
    cli: &Cli,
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
            let mut explicit_horizons = BTreeMap::new();
            for spec in horizons {
                let Some((metric, secs_str)) = spec.split_once('=') else {
                    return Err(CliError::BadArgs(format!(
                        "invalid --horizon '{spec}': expected metric=seconds"
                    )));
                };
                let secs: i64 = secs_str.parse().map_err(|_| {
                    CliError::BadArgs(format!("invalid seconds in --horizon '{spec}'"))
                })?;
                explicit_horizons.insert(metric.trim().to_string(), secs);
            }
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let mut expected_horizons = if explicit_horizons.is_empty() {
                load_default_expected_horizons(cli, home, &ledger, file)
            } else {
                BTreeMap::new()
            };
            for (k, v) in explicit_horizons {
                expected_horizons.insert(k, v);
            }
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
                        "expected_horizons": expected_horizons,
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

    let ledger = open_ledger_read_only(home)?;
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
        let ledger = open_ledger_read_only(home)?;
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

            let _lock = acquire_write_lock(home)?;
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
        let mut digest_lines = vec![format!(
            "Strategist ({}) on goal {}: strategic summary prepared.",
            ctx.provider, ctx.goal_id
        )];
        let mut nb_lines = vec![format!("# Strategist Notebook ({})", ctx.goal_id)];

        if let Some(base) = ctx.snapshot.bases.last() {
            let line = format!("Current base: {} ({}).", base.id, base.lineage);
            reply_lines.push(line.clone());
            digest_lines.push(line);
            nb_lines.push(format!("- Base {} on lineage {}.", base.id, base.lineage));
        }
        if let Some(v) = ctx.snapshot.verdicts.last() {
            let line = format!("Latest verdict: {} ({}) [{}].", v.id, v.outcome, v.id);
            reply_lines.push(line.clone());
            digest_lines.push(line);
            nb_lines.push(format!(
                "- Verdict {} outcome={} mean={} [{}].",
                v.id, v.outcome, v.mean, v.id
            ));
        }
        for leg in &ctx.snapshot.leg_outcomes {
            if !leg.surprises.is_empty() {
                let line = format!(
                    "Surprise from leg {} (unsteered={}): {} [{}].",
                    leg.leg_id,
                    leg.unsteered,
                    leg.surprises.join("; "),
                    leg.leg_id
                );
                reply_lines.push(line.clone());
                digest_lines.push(line);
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
            let line = format!("Waiting proposals: {}.", staged.join(", "));
            reply_lines.push(line.clone());
            digest_lines.push(line);
        }

        let reply = reply_lines.join("\n");
        let digest_body = digest_lines.join("\n");
        let notebook = nb_lines.join("\n") + "\n";

        Ok(StrategistSessionResponse {
            reply: Some(reply),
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

    let _lock = acquire_write_lock(home)?;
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
                let desc = format_proposal_summary(p);
                println!("  {} action={} {}", p.id, p.action, desc);
            }
        }
    }
    Ok(0)
}

fn format_proposal_summary(p: &ProposalRecord) -> String {
    if p.action == "route" {
        let mut parts = Vec::new();
        if let Some(kind) = p.payload.get("question_kind").and_then(Value::as_str) {
            parts.push(format!("kind={kind}"));
        }
        if let Some(tag) = p.payload.get("tag").and_then(Value::as_str) {
            parts.push(format!("tag={tag}"));
        }
        if let Some(slot) = p.payload.get("preferred_slot").and_then(Value::as_str) {
            parts.push(format!("slot={slot}"));
        }
        if let Some(family) = p.payload.get("preferred_family").and_then(Value::as_str) {
            parts.push(format!("family={family}"));
        }
        if let Some(model) = p.payload.get("preferred_model").and_then(Value::as_str) {
            parts.push(format!("model={model}"));
        }
        if let Some(fb) = p.payload.get("fallback").and_then(Value::as_str) {
            parts.push(format!("fallback={fb}"));
        }
        let rule_id = p
            .question
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| p.payload.get("rule_id").and_then(Value::as_str));
        if let Some(rid) = rule_id {
            parts.push(format!("rule_id={rid}"));
        }
        if let Some(note) = p.payload.get("note").and_then(Value::as_str) {
            parts.push(format!("note={note}"));
        }
        return parts.join(" ");
    }
    p.payload
        .get("statement")
        .and_then(Value::as_str)
        .or(p.question.as_deref())
        .unwrap_or("")
        .to_string()
}

fn handle_proposal_command(
    home: &Path,
    action: &ProposalCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        ProposalCommand::List { goal, all } => {
            let ledger = open_ledger_read_only(home)?;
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
                    let summary = format_proposal_summary(p);
                    println!(
                        "{} goal={} action={} state={} {}",
                        p.id, p.goal, p.action, p.state, summary
                    );
                }
            }
            Ok(0)
        }
        ProposalCommand::Accept { id } => {
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let accepted = accept_proposal(&mut ledger, id, "owner")
                .map_err(|e| CliError::Failed(e.to_string()))?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&accepted)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if let Some(ref rid) = accepted.rule_id {
                println!(
                    "accepted proposal {} (action={}, rule_id={}, seq={})",
                    accepted.proposal_id,
                    accepted.action.as_str(),
                    rid,
                    accepted.event_seq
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
            let _lock = acquire_write_lock(home)?;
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
            let ledger = open_ledger_read_only(home)?;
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
            let _lock = acquire_write_lock(home)?;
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
            let _lock = acquire_write_lock(home)?;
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
            let _lock = acquire_write_lock(home)?;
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
            let _lock = acquire_write_lock(home)?;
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

fn handle_slot_command(
    home: &Path,
    action: &SlotCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        SlotCommand::List => {
            let slots = match try_open_ledger_read_only(home)? {
                Some(ledger) => list_effective_provider_slots(&ledger)
                    .map_err(|e| CliError::Failed(e.to_string()))?,
                None => default_provider_slots(),
            };
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&slots)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if slots.is_empty() {
                println!("slots: none");
            } else {
                for s in &slots {
                    println!(
                        "{} vendor={} family={} model={} share={:.1}% enabled={} max_concurrent={} profile_dir={}",
                        s.slot_id,
                        s.vendor,
                        s.family,
                        s.model.as_deref().unwrap_or("-"),
                        s.share_pct,
                        s.enabled,
                        s.max_concurrent,
                        s.profile_dir.as_deref().unwrap_or("-"),
                    );
                }
            }
            Ok(0)
        }
        SlotCommand::Add {
            slot_id,
            vendor,
            model,
            share,
            max_concurrent,
            profile_dir,
            disabled,
        } => {
            let mut slot = ProviderSlot::new(slot_id, vendor).map_err(map_routing_err)?;
            slot.model = model.clone();
            slot.profile_dir = profile_dir.clone();
            slot.share_pct = *share;
            slot.enabled = !disabled;
            slot.max_concurrent = *max_concurrent;
            slot.validate().map_err(map_routing_err)?;

            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev = upsert_provider_slot(&mut ledger, &slot, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "slot": slot,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "slot saved: {} vendor={} family={} model={} share={:.1}% enabled={} max_concurrent={} profile_dir={} (seq={})",
                    slot.slot_id,
                    slot.vendor,
                    slot.family,
                    slot.model.as_deref().unwrap_or("-"),
                    slot.share_pct,
                    slot.enabled,
                    slot.max_concurrent,
                    slot.profile_dir.as_deref().unwrap_or("-"),
                    ev.seq,
                );
            }
            Ok(0)
        }
        SlotCommand::Share { slot_id, pct } => {
            validate_identifier(slot_id, "slot_id").map_err(map_routing_err)?;
            if !pct.is_finite() || !(0.0..=100.0).contains(pct) {
                return Err(CliError::BadArgs(format!(
                    "invalid share_pct '{pct}': must be finite and within 0.0..=100.0 (D65)"
                )));
            }
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev =
                set_slot_share_pct(&mut ledger, slot_id, *pct, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "slot_id": slot_id,
                        "share_pct": pct,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "slot {} share_pct updated to {:.1}% (seq={})",
                    slot_id, pct, ev.seq
                );
            }
            Ok(0)
        }
        SlotCommand::Enable { slot_id } => {
            validate_identifier(slot_id, "slot_id").map_err(map_routing_err)?;
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev =
                set_slot_enabled(&mut ledger, slot_id, true, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "slot_id": slot_id,
                        "enabled": true,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("slot {} enabled (seq={})", slot_id, ev.seq);
            }
            Ok(0)
        }
        SlotCommand::Disable { slot_id } => {
            validate_identifier(slot_id, "slot_id").map_err(map_routing_err)?;
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev =
                set_slot_enabled(&mut ledger, slot_id, false, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "slot_id": slot_id,
                        "enabled": false,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("slot {} disabled (seq={})", slot_id, ev.seq);
            }
            Ok(0)
        }
        SlotCommand::Remove { slot_id } => {
            validate_identifier(slot_id, "slot_id").map_err(map_routing_err)?;
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev =
                remove_provider_slot(&mut ledger, slot_id, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "slot_id": slot_id,
                        "removed": true,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("slot {} removed (seq={})", slot_id, ev.seq);
            }
            Ok(0)
        }
    }
}

struct LatestQuotaRow {
    win: String,
    used: f64,
    resets_at: Option<String>,
}

fn load_slot_runtime_states(
    ledger: &Ledger,
    slots: &[ProviderSlot],
    now: DateTime<Utc>,
) -> Result<Vec<SlotRuntimeState>, CliError> {
    // 1. Load latest quota_sample per (provider, win) ordered by seq ASC.
    let mut latest_quota: BTreeMap<(String, String), LatestQuotaRow> = BTreeMap::new();
    {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT provider, win, used, resets_at FROM quota_sample ORDER BY seq ASC")
            .map_err(|e| CliError::Failed(e.to_string()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| CliError::Failed(e.to_string()))?;
        while let Some(r) = rows.next().map_err(|e| CliError::Failed(e.to_string()))? {
            let provider: String = r.get(0).map_err(|e| CliError::Failed(e.to_string()))?;
            let win: String = r.get(1).map_err(|e| CliError::Failed(e.to_string()))?;
            let used: f64 = r.get(2).map_err(|e| CliError::Failed(e.to_string()))?;
            let resets_at: Option<String> =
                r.get(3).map_err(|e| CliError::Failed(e.to_string()))?;
            latest_quota.insert(
                (provider, win.clone()),
                LatestQuotaRow {
                    win,
                    used,
                    resets_at,
                },
            );
        }
    }

    // 2. Count active legs per provider/slot.
    let mut active_legs_by_provider: BTreeMap<String, u32> = BTreeMap::new();
    {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT provider, COUNT(1) FROM leg \
                 WHERE state IN ('starting', 'running') GROUP BY provider",
            )
            .map_err(|e| CliError::Failed(e.to_string()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| CliError::Failed(e.to_string()))?;
        while let Some(r) = rows.next().map_err(|e| CliError::Failed(e.to_string()))? {
            let provider: String = r.get(0).map_err(|e| CliError::Failed(e.to_string()))?;
            let count: i64 = r.get(1).map_err(|e| CliError::Failed(e.to_string()))?;
            active_legs_by_provider.insert(provider, u32::try_from(count.max(0)).unwrap_or(0));
        }
    }

    // 3. Helper to pick most constrained latest quota sample for a provider key.
    let pick_quota = |key: &str| -> Option<&LatestQuotaRow> {
        let mut matches: Vec<&LatestQuotaRow> = latest_quota
            .iter()
            .filter(|((prov, _), _)| prov == key)
            .map(|(_, row)| row)
            .collect();
        if matches.is_empty() {
            return None;
        }
        matches.sort_by(|a, b| {
            if (a.used - b.used).abs() > 1e-12 {
                b.used.total_cmp(&a.used)
            } else {
                let a_rem = a
                    .resets_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| (dt.with_timezone(&Utc) - now).num_seconds().max(0))
                    .unwrap_or(i64::MAX);
                let b_rem = b
                    .resets_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| (dt.with_timezone(&Utc) - now).num_seconds().max(0))
                    .unwrap_or(i64::MAX);
                a_rem.cmp(&b_rem).then_with(|| a.win.cmp(&b.win))
            }
        });
        matches.first().copied()
    };

    let mut out = Vec::with_capacity(slots.len());
    for slot in slots {
        let attested_overflow_off = slot_overflow_attested_off(ledger, slot)
            .map_err(|e| CliError::Failed(e.to_string()))?;
        let clearance = compute_slot_clearance(ledger, slot)
            .map_err(|e| CliError::Failed(e.to_string()))?
            .clearance;

        let matched_quota = pick_quota(&slot.slot_id).or_else(|| {
            if slot.is_default_slot() {
                pick_quota(&slot.vendor)
            } else {
                None
            }
        });
        let (used_fraction, seconds_until_reset, window_duration_secs) = match matched_quota {
            Some(q) => {
                let secs_left = q
                    .resets_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| (dt.with_timezone(&Utc) - now).num_seconds().max(0));
                let win_dur = Some(default_window_duration(&q.win).num_seconds());
                (q.used, secs_left, win_dur)
            }
            None => (0.0, None, None),
        };

        let mut active_legs = active_legs_by_provider
            .get(&slot.slot_id)
            .copied()
            .unwrap_or(0);
        if slot.is_default_slot() {
            active_legs = active_legs.saturating_add(
                active_legs_by_provider
                    .get(&slot.vendor)
                    .copied()
                    .unwrap_or(0),
            );
        }

        let is_state_throttled = |key: &str| -> Result<bool, CliError> {
            let Some(val) = ledger
                .get_state(&format!("provider:{key}"))
                .map_err(|e| CliError::Failed(e.to_string()))?
            else {
                return Ok(false);
            };
            let st = val.get("state").and_then(Value::as_str).unwrap_or("open");
            Ok(matches!(
                st,
                "paced" | "closed" | "quarantined" | "disabled"
            ))
        };
        let is_paused = |key: &str| -> Result<bool, CliError> {
            let Some(val) = ledger
                .get_state(&format!("pause:{key}"))
                .map_err(|e| CliError::Failed(e.to_string()))?
            else {
                return Ok(false);
            };
            Ok(val.get("active").and_then(Value::as_bool).unwrap_or(false))
        };

        let mut throttled_or_closed = is_state_throttled(&slot.slot_id)?
            || is_paused(&slot.slot_id)?
            || is_paused(&slot.vendor)?;
        if !throttled_or_closed && slot.is_default_slot() {
            throttled_or_closed = is_state_throttled(&slot.vendor)?;
        }

        out.push(SlotRuntimeState {
            slot: slot.clone(),
            attested_overflow_off,
            clearance,
            used_fraction,
            seconds_until_reset,
            window_duration_secs,
            active_legs,
            throttled_or_closed,
            yield_weight: None,
        });
    }
    Ok(out)
}

fn route_decision_mode_label(mode: RouteDecisionMode) -> &'static str {
    match mode {
        RouteDecisionMode::ExplicitRule => "ExplicitRule",
        RouteDecisionMode::UsageAutoBalance => "UsageAutoBalance",
        RouteDecisionMode::WaitingForPreferred => "WaitingForPreferred",
        RouteDecisionMode::NoEligibleSlot => "NoEligibleSlot",
    }
}

fn handle_route_command(
    home: &Path,
    action: &RouteCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        RouteCommand::List => {
            let rules = match try_open_ledger_read_only(home)? {
                Some(ledger) => {
                    list_routing_rules(&ledger).map_err(|e| CliError::Failed(e.to_string()))?
                }
                None => Vec::new(),
            };
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rules)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else if rules.is_empty() {
                println!("routing rules: none");
            } else {
                for r in &rules {
                    let note_part = r
                        .note
                        .as_deref()
                        .map(|n| format!(" note={n}"))
                        .unwrap_or_default();
                    println!(
                        "{} kind={} goal={} tag={} slot={} family={} model={} fallback={} enabled={}{}",
                        r.rule_id,
                        r.question_kind,
                        r.goal.as_deref().unwrap_or("*"),
                        r.tag.as_deref().unwrap_or("*"),
                        r.preferred_slot.as_deref().unwrap_or("-"),
                        r.preferred_family.as_deref().unwrap_or("-"),
                        r.preferred_model.as_deref().unwrap_or("-"),
                        r.fallback.as_str(),
                        r.enabled,
                        note_part,
                    );
                }
            }
            Ok(0)
        }
        RouteCommand::Set {
            kind,
            slot,
            family,
            model,
            goal,
            tag,
            fallback,
            note,
            id,
        } => {
            let fb = RouteFallback::parse(fallback).map_err(map_routing_err)?;
            let preview_rule = RoutingRule {
                rule_id: id.clone().unwrap_or_else(|| "rr0".to_string()),
                goal: goal.clone(),
                question_kind: kind.clone(),
                tag: tag.clone(),
                preferred_slot: slot.clone(),
                preferred_family: family.clone(),
                preferred_model: model.clone(),
                fallback: fb,
                enabled: true,
                note: note.clone(),
            };
            preview_rule.validate().map_err(map_routing_err)?;

            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let rule_id = match id {
                Some(explicit) => explicit.clone(),
                None => ledger
                    .next_id("rr")
                    .map_err(|e| CliError::Failed(e.to_string()))?,
            };
            let mut rule = preview_rule;
            rule.rule_id = rule_id;
            let ev = upsert_routing_rule(&mut ledger, &rule, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "rule": rule,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!(
                    "routing rule saved: {} kind={} goal={} tag={} slot={} family={} model={} fallback={} (seq={})",
                    rule.rule_id,
                    rule.question_kind,
                    rule.goal.as_deref().unwrap_or("*"),
                    rule.tag.as_deref().unwrap_or("*"),
                    rule.preferred_slot.as_deref().unwrap_or("-"),
                    rule.preferred_family.as_deref().unwrap_or("-"),
                    rule.preferred_model.as_deref().unwrap_or("-"),
                    rule.fallback.as_str(),
                    ev.seq,
                );
            }
            Ok(0)
        }
        RouteCommand::Clear { rule_id } => {
            validate_identifier(rule_id, "rule_id").map_err(map_routing_err)?;
            let _lock = acquire_write_lock(home)?;
            let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
            let ev = remove_routing_rule(&mut ledger, rule_id, "owner").map_err(map_routing_err)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "rule_id": rule_id,
                        "removed": true,
                        "event_seq": ev.seq,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("routing rule {} removed (seq={})", rule_id, ev.seq);
            }
            Ok(0)
        }
        RouteCommand::Explain {
            kind,
            goal,
            tag,
            class,
            unsteered,
        } => {
            if kind == "*" || !VALID_ROUTING_QUESTION_KINDS.contains(&kind.as_str()) {
                return Err(CliError::BadArgs(format!(
                    "invalid --kind '{kind}': expected one of account, build, lift, combine, measure-design, judge-build, break"
                )));
            }
            let required_class = match class.trim().to_ascii_lowercase().as_str() {
                "open" => PrivacyClass::Open,
                "private" => PrivacyClass::Private,
                other => {
                    return Err(CliError::BadArgs(format!(
                        "invalid --class '{other}': expected 'open' or 'private'"
                    )));
                }
            };
            let now = Utc::now();
            let (runtime_slots, rules) = match try_open_ledger_read_only(home)? {
                Some(ledger) => {
                    let slots = list_effective_provider_slots(&ledger)
                        .map_err(|e| CliError::Failed(e.to_string()))?;
                    let states = load_slot_runtime_states(&ledger, &slots, now)?;
                    let rules =
                        list_routing_rules(&ledger).map_err(|e| CliError::Failed(e.to_string()))?;
                    (states, rules)
                }
                None => {
                    let defaults = default_provider_slots();
                    let states = defaults
                        .into_iter()
                        .map(|slot| SlotRuntimeState {
                            slot,
                            attested_overflow_off: false,
                            clearance: PrivacyClass::Open,
                            used_fraction: 0.0,
                            seconds_until_reset: None,
                            window_duration_secs: None,
                            active_legs: 0,
                            throttled_or_closed: false,
                            yield_weight: None,
                        })
                        .collect();
                    (states, Vec::new())
                }
            };

            let req = RouteTaskRequest {
                goal: goal.clone(),
                question_kind: kind.clone(),
                tag: tag.clone(),
                required_class,
                sealed_to: None,
                unsteered: *unsteered,
                excluded_families: Vec::new(),
            };
            let decision = select_slot_for_task(&req, &runtime_slots, &rules);

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&decision)
                        .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                println!("decision: {}", route_decision_mode_label(decision.mode));
                println!(
                    "selected_slot: {} (family={}, model={})",
                    decision.selected_slot.as_deref().unwrap_or("none"),
                    decision.selected_family.as_deref().unwrap_or("-"),
                    decision.selected_model.as_deref().unwrap_or("-"),
                );
                println!(
                    "matched_rule: {}",
                    decision.matched_rule_id.as_deref().unwrap_or("none")
                );
                println!("reason: {}", decision.reason);
                println!("candidates:");
                for c in &decision.candidates {
                    if c.eligible {
                        println!(
                            "  {} vendor={} family={} model={} eligible=true headroom={:.1}% urgency=+{:.1}% yield={:.2}x score={:.4} matches_rule={}",
                            c.slot_id,
                            c.vendor,
                            c.family,
                            c.model.as_deref().unwrap_or("-"),
                            c.remaining_share_ratio * 100.0,
                            c.reset_urgency_boost * 100.0,
                            c.yield_multiplier,
                            c.total_score,
                            c.matches_rule,
                        );
                    } else {
                        println!(
                            "  {} vendor={} family={} model={} eligible=false rejected={} matches_rule={}",
                            c.slot_id,
                            c.vendor,
                            c.family,
                            c.model.as_deref().unwrap_or("-"),
                            c.rejection_reason.as_deref().unwrap_or("ineligible"),
                            c.matches_rule,
                        );
                    }
                }
            }
            Ok(0)
        }
    }
}

fn handle_fleet_command(
    home: &Path,
    max_legs: Option<u32>,
    auto_balance: Option<bool>,
    json_mode: bool,
) -> Result<i32, CliError> {
    if max_legs.is_none() && auto_balance.is_none() {
        let cfg = match try_open_ledger_read_only(home)? {
            Some(ledger) => {
                load_fleet_config(&ledger).map_err(|e| CliError::Failed(e.to_string()))?
            }
            None => FleetResourceConfig::default(),
        };
        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&cfg).map_err(|e| CliError::Failed(e.to_string()))?
            );
        } else {
            println!("max_total_legs: {}", cfg.max_total_legs);
            println!("auto_balance: {}", cfg.auto_balance);
        }
        return Ok(0);
    }

    if let Some(0) = max_legs {
        return Err(CliError::BadArgs(
            "invalid --max-legs '0': must be >= 1 (D66)".to_string(),
        ));
    }

    let _lock = acquire_write_lock(home)?;
    let mut ledger = Ledger::open(home).map_err(|e| CliError::Failed(e.to_string()))?;
    let mut cfg = load_fleet_config(&ledger).map_err(|e| CliError::Failed(e.to_string()))?;
    if let Some(m) = max_legs {
        cfg.max_total_legs = m;
    }
    if let Some(ab) = auto_balance {
        cfg.auto_balance = ab;
    }
    cfg.validate().map_err(map_routing_err)?;
    let ev = set_fleet_config(&mut ledger, &cfg, "owner").map_err(map_routing_err)?;
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "max_total_legs": cfg.max_total_legs,
                "auto_balance": cfg.auto_balance,
                "event_seq": ev.seq,
            }))
            .map_err(|e| CliError::Failed(e.to_string()))?
        );
    } else {
        println!(
            "fleet config updated: max_total_legs={} auto_balance={} (seq={})",
            cfg.max_total_legs, cfg.auto_balance, ev.seq
        );
    }
    Ok(0)
}

fn handle_service_command(
    cli: &Cli,
    home: &Path,
    action: &ServiceCommand,
    json_mode: bool,
) -> Result<i32, CliError> {
    match action {
        ServiceCommand::Print {
            systemd,
            launchd,
            hx_bin,
            pack_dir,
            work_dir,
            user,
            restart_sec,
        } => {
            if *systemd == *launchd {
                return Err(CliError::BadArgs(
                    "specify exactly one of --systemd or --launchd".to_string(),
                ));
            }
            if *restart_sec == 0 {
                return Err(CliError::BadArgs(
                    "invalid --restart-sec '0': must be >= 1".to_string(),
                ));
            }
            let resolved_bin = hx_bin.clone().unwrap_or_else(|| {
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/local/bin/hx"))
            });
            let resolved_pack = pack_dir
                .clone()
                .or_else(|| cli.pack.clone())
                .or_else(|| std::env::var_os("HX_PACK").map(PathBuf::from))
                .unwrap_or_else(|| home.join("pack"));
            let resolved_work = work_dir
                .clone()
                .or_else(|| std::env::var_os("HX_WORK").map(PathBuf::from))
                .unwrap_or_else(|| home.join("work"));
            let cfg = ServiceUnitConfig {
                hx_bin: resolved_bin,
                hx_home: home.to_path_buf(),
                pack_dir: resolved_pack,
                work_dir: resolved_work,
                user: user.clone(),
                restart_sec: *restart_sec,
            };
            let (target, rendered) = if *systemd {
                (
                    "systemd",
                    try_render_systemd_service(&cfg).map_err(map_service_err)?,
                )
            } else {
                (
                    "launchd",
                    try_render_launchd_plist(&cfg).map_err(map_service_err)?,
                )
            };
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "target": target,
                        "hx_bin": cfg.hx_bin,
                        "hx_home": cfg.hx_home,
                        "pack_dir": cfg.pack_dir,
                        "work_dir": cfg.work_dir,
                        "user": cfg.user,
                        "restart_sec": cfg.restart_sec,
                        "content": rendered,
                    }))
                    .map_err(|e| CliError::Failed(e.to_string()))?
                );
            } else {
                print!("{rendered}");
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
        assert!(matches!(
            Cli::try_parse_from(["hx", "slot", "list"]).unwrap().command,
            SubCommand::Slot {
                action: SlotCommand::List
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "hx",
                "slot",
                "add",
                "claude:1",
                "--vendor",
                "claude",
                "--model",
                "claude-opus-4-6",
                "--share",
                "75",
                "--max-concurrent",
                "2",
                "--profile-dir",
                "/tmp/p1",
                "--disabled"
            ])
            .unwrap()
            .command,
            SubCommand::Slot {
                action: SlotCommand::Add { disabled: true, .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "slot", "share", "claude:1", "40"])
                .unwrap()
                .command,
            SubCommand::Slot {
                action: SlotCommand::Share { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "slot", "enable", "claude:1"])
                .unwrap()
                .command,
            SubCommand::Slot {
                action: SlotCommand::Enable { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "slot", "disable", "claude:1"])
                .unwrap()
                .command,
            SubCommand::Slot {
                action: SlotCommand::Disable { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "slot", "remove", "claude:1"])
                .unwrap()
                .command,
            SubCommand::Slot {
                action: SlotCommand::Remove { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "route", "list"])
                .unwrap()
                .command,
            SubCommand::Route {
                action: RouteCommand::List
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "hx",
                "route",
                "set",
                "--kind",
                "build",
                "--slot",
                "claude:1",
                "--fallback",
                "wait",
                "--id",
                "r1"
            ])
            .unwrap()
            .command,
            SubCommand::Route {
                action: RouteCommand::Set { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "route", "clear", "r1"])
                .unwrap()
                .command,
            SubCommand::Route {
                action: RouteCommand::Clear { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "hx",
                "route",
                "explain",
                "--kind",
                "build",
                "--class",
                "private",
                "--unsteered"
            ])
            .unwrap()
            .command,
            SubCommand::Route {
                action: RouteCommand::Explain {
                    unsteered: true,
                    ..
                }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "fleet"]).unwrap().command,
            SubCommand::Fleet {
                max_legs: None,
                auto_balance: None
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "fleet", "--max-legs", "5", "--auto-balance", "false"])
                .unwrap()
                .command,
            SubCommand::Fleet {
                max_legs: Some(5),
                auto_balance: Some(false)
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "hx",
                "service",
                "print",
                "--systemd",
                "--hx-bin",
                "/usr/local/bin/hx",
                "--pack-dir",
                "/opt/pack",
                "--user",
                "hx",
                "--restart-sec",
                "10"
            ])
            .unwrap()
            .command,
            SubCommand::Service {
                action: ServiceCommand::Print {
                    systemd: true,
                    launchd: false,
                    restart_sec: 10,
                    ..
                }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hx", "service", "print", "--launchd"])
                .unwrap()
                .command,
            SubCommand::Service {
                action: ServiceCommand::Print {
                    systemd: false,
                    launchd: true,
                    ..
                }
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
