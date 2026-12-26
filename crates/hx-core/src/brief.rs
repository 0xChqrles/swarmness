//! Brief compiler (`account`, `build`, `lift`, and `combine` templates),
//! strict citation validator, blind-pair hash verifier, and `result.json` validator
//! (`docs/spec/05-work-lifecycle.md` §8, `docs/spec/02-data-model.md` §9.1–§9.2,
//! `docs/spec/08-privacy-and-release.md`, M1-11, M2-07, M2-09, M2-10, D11, D26, D28, D31).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::sha256_hex;
use crate::charter::{goal_for_work, load_charter, parse_and_validate_charter, Charter, WorkGoal};
use crate::error::{HxCoreError, Result};
use crate::ledger::Ledger;
use crate::privacy::DispatchGate;
pub use crate::privacy::PrivacyClass;

/// Text template for `account` legs (`docs/spec/05-work-lifecycle.md` §8.3).
pub const ACCOUNT_TEMPLATE: &str = include_str!("../templates/account.txt");

/// Text template for `build` legs (`docs/spec/05-work-lifecycle.md` §8.4).
pub const BUILD_TEMPLATE: &str = include_str!("../templates/build.txt");

/// Text template for `lift` legs (`docs/spec/05-work-lifecycle.md` §8.5).
pub const LIFT_TEMPLATE: &str = include_str!("../templates/lift.txt");

/// Text template for `combine` legs (`docs/spec/05-work-lifecycle.md` §8.6).
pub const COMBINE_TEMPLATE: &str = include_str!("../templates/combine.txt");

/// Text template for `measure-design` legs (`docs/spec/05-work-lifecycle.md` §10.6, M5-08).
pub const MEASURE_DESIGN_TEMPLATE: &str = include_str!("../templates/measure-design.txt");

/// Text template for `judge-build` legs (`docs/spec/05-work-lifecycle.md` §10.7, M5-08).
pub const JUDGE_BUILD_TEMPLATE: &str = include_str!("../templates/judge-build.txt");

/// Text template for `break` legs (`docs/spec/05-work-lifecycle.md` §10.8, M5-08).
pub const BREAK_TEMPLATE: &str = include_str!("../templates/break.txt");

/// Maximum lines of measured/derived facts in a standard brief (one page, §8.1 rule 4).
pub const MAX_FACT_LINES: usize = 40;

/// Default fact line cap in compact mode for `CONTEXT` recovery (M1-T01d).
pub const DEFAULT_COMPACT_MAX_FACTS: usize = 8;

/// Maximum summary length in `result.json` (`02-data-model.md` §9.2).
pub const MAX_SUMMARY_CHARS: usize = 400;

/// Maximum cards per leg in `result.json` (`02-data-model.md` §9.2, §7.1).
pub const MAX_CARDS_PER_LEG: usize = 3;

/// Default leg ceiling in minutes (`05-work-lifecycle.md` §5.3).
pub const DEFAULT_CEILING_MINUTES: u32 = 90;

/// Default leg ceiling in minutes for `lift` legs (`05-work-lifecycle.md` §5.3).
pub const DEFAULT_LIFT_CEILING_MINUTES: u32 = 20;

/// `{price_block}` of a step that names no pool and has no price (§8.7).
const UNMEASURED_STEP_BLOCK: &str = "If your form would take you more than about an hour to build, look first for the cheapest check that could show that it cannot work, and run that check. If it takes minutes, build it and hand it to the judge.";

/// The sentence before it: whether the judge has already ruled on this question.
const NOTHING_MEASURED: &str = "Nothing was measured for this question yet.";
const NO_PRICE_MEASURED: &str =
    "No price was measured for this question. The verdicts that it has are listed below.";

/// `{account_task}`, `{account_deliver}`, `{account_answer}` of an account of a subsystem (§8.7).
const ACCOUNT_COST_TASK: &str = "Account for this subsystem: compare what the code must do with what the stored trials show it does.";
const ACCOUNT_COST_DELIVER: &str = include_str!("../templates/account-cost.txt");
const ACCOUNT_COST_ANSWER: &str = "decisive if the table is complete for this subsystem, partial if not, blocked if you could not work";

/// The same three slots for an account that names no subsystem (§8.7).
const ACCOUNT_OPEN_TASK: &str = "Find out what is known about this question, what is missing, and what already failed. Answer the question as it is asked.";
const ACCOUNT_OPEN_DELIVER: &str = include_str!("../templates/account-open.txt");
const ACCOUNT_OPEN_ANSWER: &str =
    "decisive if your summary answers the question, partial if not, blocked if you could not work";

/// Compilation mode controlling brief size (`Standard` vs `Compact` for M1-T01d `CONTEXT` recovery).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BriefMode {
    /// Standard brief: up to 40 lines (1 page) of measured/derived facts.
    Standard,
    /// Smaller brief for `CONTEXT` recovery (M1-T01d): fewer facts and tighter closed/board caps.
    Compact { max_fact_lines: usize },
}

impl BriefMode {
    /// Default compact mode with `DEFAULT_COMPACT_MAX_FACTS` facts.
    pub fn compact_default() -> Self {
        Self::Compact {
            max_fact_lines: DEFAULT_COMPACT_MAX_FACTS,
        }
    }
}

/// One row of an `account` table (*must / does / excess / owner*, `02-data-model.md` §9.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountRow {
    pub what: String,
    pub must: f64,
    pub does: f64,
    pub excess: f64,
    pub unit: String,
    pub owner: String,
    pub evidence: Vec<String>,
}

/// Snapshot of one active leg on the board (who is working on what, never findings — D29).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardEntry {
    pub question: String,
    pub kind: String,
    pub pool: Option<String>,
    pub family: String,
    pub state: String,
}

/// Context for a successor leg (`05-work-lifecycle.md` §5.5 & §8.7, D7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffContext {
    pub previous_leg: String,
    pub end_class: String,
    pub diff_file: String,
    /// Optional explicit unfinished text (must match stored `previous_leg` result blob if numeric);
    /// when `None`, loaded from `previous_leg`'s `result_hash` blob if present.
    pub unfinished: Option<String>,
}

/// Context for a reopening `build` question (`05-work-lifecycle.md` §7.2 & §8.7, rule 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReopenContext {
    pub closure_id: String,
    pub fact_id: String,
}

/// Context for a `lift` question (`05-work-lifecycle.md` §2.6 & §8.5, M2-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiftContext {
    /// Public item ID (`u*`) stored in `public_item`.
    pub item_id: String,
    /// Where the item was published (digit-free prose, e.g. `"public list"`).
    pub item_source: Option<String>,
    /// Target public tree hash to port onto (defaults to best `open` base commit or item parent).
    pub public_tree: Option<String>,
    /// Optional override for the rival mechanism text (defaults to `public_item.note_hash` / `pieces`).
    pub mechanism_text: Option<String>,
}

/// One piece entry for a `combine` brief (`05-work-lifecycle.md` §8.2 & §8.6, M2-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombinePieceSpec {
    pub piece_id: String,
    pub patch_file: String,
}

/// Context for a `combine` question (`05-work-lifecycle.md` §8.6, M2-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombineContext {
    pub pieces: Vec<CombinePieceSpec>,
}

/// Context for a `measure-design` question (`05-work-lifecycle.md` §10.6 & §10.9, M5-08).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasureDesignContext {
    pub goal_id: String,
    /// Path to the plan form in `inbox/` (default `"inbox/plan.form.toml"`).
    pub plan_form: String,
    /// Optional paths of two prior plans to merge (when owner requests a third-family merge).
    #[serde(default)]
    pub merge_plan_files: Vec<String>,
}

/// Upheld judge issue or open exploit handed to a `judge-build` leg (`05-work-lifecycle.md` §10.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JudgeBuildIssue {
    /// Upheld judge issue (`claim` of kind `'issue'`).
    UpheldIssue {
        claim_id: String,
        example_id: Option<String>,
    },
    /// Open exploit (`exploit` record) — ONLY handed to a `judge-build` leg filed to guard it (S2).
    GuardExploit {
        exploit_id: String,
        entry_path: String,
    },
}

/// Context for a `judge-build` question (`05-work-lifecycle.md` §10.7 & §10.9, M5-08).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeBuildContext {
    pub goal_id: String,
    pub judge_id: String,
    pub plan_id: String,
    pub plan_file: String,
    pub judge_editable: Vec<String>,
    /// Path of the `fit` pairs in `inbox/`, or `None` ("none yet") before the owner has rated.
    /// Must NEVER point to `test`, `retest`, or `audit` pairs (S2).
    pub fit_pairs_path: Option<String>,
    /// Optional pilot sample size from the adopted plan (`pilot_items` cited with `[plan_id]`).
    pub pilot_items: Option<usize>,
    /// Optional upheld issue or open exploit to guard.
    pub issue: Option<JudgeBuildIssue>,
}

/// Context for a `break` question (`05-work-lifecycle.md` §10.8 & §10.9, M5-08, S4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakContext {
    pub goal_id: String,
    pub judge_id: String,
    /// Path to the readable working part of the draft judge in the clone (default `"judge/"`).
    pub working_part: String,
    /// Families that wrote any file of the working part; rule S4 refuses all of them.
    pub working_part_authors: Vec<String>,
}

/// Input parameters for [`compile_brief`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefRequest {
    pub leg_id: String,
    pub question_id: String,
    pub family: String,
    pub vendor_clearance: PrivacyClass,
    pub ceiling_minutes: u32,
    pub unit: String,
    pub editable: Vec<String>,
    pub contract_path: String,
    /// Required/recommended for `account` questions; falls back to question pool or `"general"`.
    pub subsystem: Option<String>,
    /// Optional custom `{sources}` prose for `account` questions (must contain no uncited numbers).
    pub sources_description: Option<String>,
    /// Additional topic filters beyond `question.pool` and `subsystem`.
    pub topics: Vec<String>,
    /// Optional rows from a prior account relevant to a `build` question's pool.
    pub account_rows: Vec<AccountRow>,
    /// Present for successor legs (D7).
    pub handoff: Option<HandoffContext>,
    /// Present for reopening a closure (`build` only, rule 3).
    pub reopen: Option<ReopenContext>,
    /// Optional context for `lift` questions (M2-09); auto-resolved from `question.sources` when `None`.
    pub lift: Option<LiftContext>,
    /// Optional context for `combine` questions (M2-10); auto-resolved from `question.sources` when `None`.
    pub combine: Option<CombineContext>,
    /// Context for `measure-design` questions (M5-08).
    pub measure_design: Option<MeasureDesignContext>,
    /// Context for `judge-build` questions (M5-08).
    pub judge_build: Option<JudgeBuildContext>,
    /// Context for `break` questions (M5-08).
    pub break_ctx: Option<BreakContext>,
    /// When set on a `build` question whose judge was built by legs, adds the honest-exit
    /// judge-issue rule (`05-work-lifecycle.md` §10.9, D49).
    pub working_part_for_issue_exit: Option<String>,
    /// Marks the D17 largest-measured-pool lane (`build` only).
    pub largest_pool_lane: bool,
    /// `Standard` (up to 40 fact lines) or `Compact` (smaller brief for M1-T01d `CONTEXT` recovery).
    pub mode: BriefMode,
    /// Optional pre-captured board snapshot shared across a blind pair (§8.1 rule 6).
    pub board_snapshot: Option<Vec<BoardEntry>>,
}

impl BriefRequest {
    /// Constructs a sensible default request for `(leg_id, question_id, family, vendor_clearance)`.
    pub fn new(
        leg_id: impl Into<String>,
        question_id: impl Into<String>,
        family: impl Into<String>,
        vendor_clearance: PrivacyClass,
    ) -> Self {
        Self {
            leg_id: leg_id.into(),
            question_id: question_id.into(),
            family: family.into(),
            vendor_clearance,
            ceiling_minutes: DEFAULT_CEILING_MINUTES,
            unit: "units".to_string(),
            editable: vec!["src/".to_string()],
            contract_path: "inbox/contract.md".to_string(),
            subsystem: None,
            sources_description: None,
            topics: Vec::new(),
            account_rows: Vec::new(),
            handoff: None,
            reopen: None,
            lift: None,
            combine: None,
            measure_design: None,
            judge_build: None,
            break_ctx: None,
            working_part_for_issue_exit: None,
            largest_pool_lane: false,
            mode: BriefMode::Standard,
            board_snapshot: None,
        }
    }
}

/// Output of [`compile_brief`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledBrief {
    pub text: String,
    pub sha256: String,
    pub class: PrivacyClass,
    pub line_count: usize,
    /// The question is quoted as the owner's own words.
    #[serde(default)]
    pub is_owner_question: bool,
}

impl CompiledBrief {
    /// `text`, this brief or this brief with an addition, as the dispatch gate reads it: without the
    /// owner's own words, in which nothing is a record id (`05-work-lifecycle.md` §8.1 rule 3).
    pub fn for_gate(&self, text: &str) -> String {
        without_owner_words(text, self.is_owner_question)
    }
}

/// One card inside `result.json` (`02-data-model.md` §9.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultCard {
    pub mechanism: String,
    pub origin: String,
    pub count: String,
    pub cheapest_test: String,
    #[serde(default)]
    pub pool: Option<String>,
}

/// Validated `result.json` handed in by a leg (`02-data-model.md` §9.2, D31).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegResult {
    pub v: u32,
    pub question: String,
    pub answer: String,
    pub summary: String,
    pub commit: String,
    pub evidence: Vec<String>,
    pub cards: Vec<ResultCard>,
    #[serde(default)]
    pub account: Vec<AccountRow>,
    pub surprises: Vec<String>,
    pub unfinished: String,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub issue: Option<String>,
}

struct QuestionRow {
    id: String,
    kind: String,
    statement: String,
    pool: Option<String>,
    price: Option<String>,
    target: Option<f64>,
    class: PrivacyClass,
    sealed_to: Option<String>,
    card_allowance: i64,
    base: Option<String>,
    goal: Option<String>,
    judge: Option<String>,
    sources: Vec<String>,
}

impl QuestionRow {
    fn has_no_pool(&self) -> bool {
        self.pool.as_deref().is_none_or(|p| p.trim().is_empty())
    }

    /// No pool, or the one that the harness makes up for its own check of a fact (D19): there is no
    /// cost to account for.
    fn has_no_subsystem(&self) -> bool {
        self.has_no_pool()
            || self
                .pool
                .as_deref()
                .is_some_and(|p| p.starts_with("probe:"))
    }
}

struct BaseRow {
    id: String,
    commit_hash: String,
    class: PrivacyClass,
}

struct ClaimRow {
    id: String,
    kind: String,
    statement: String,
    origin: String,
    base: Option<String>,
    scope: Option<String>,
    topics: Vec<String>,
    class: PrivacyClass,
    sealed_to: Option<String>,
    stale: bool,
    embargo: Option<String>,
    withdrawn: bool,
    removed: Option<String>,
    value: Option<f64>,
    se: Option<f64>,
    jobs: Option<i64>,
    pool: Option<String>,
    form: Option<String>,
    killed_by: Option<String>,
    added_at: String,
}

struct PieceRow {
    id: String,
    state: String,
    switch: String,
    value: Option<f64>,
    base: Option<String>,
    class: PrivacyClass,
    sealed_to: Option<String>,
}

/// Compiles a method-free brief for an `account`, `build`, `lift`, or `combine`
/// question from `ledger`.
///
/// Enforces:
/// - D11: refuses with `stale_price` when a `build` question cites a stale price.
/// - D28: targets and no method prose; `"This pool was measured at ..."` /
///   `"Assume an exact form exists"` appear ONLY when a non-stale `measured` price exists.
/// - Privacy wall (`08-privacy-and-release.md`): every brief passes [`DispatchGate`];
///   `lift` briefs are strictly `Open` and contain ZERO private records or prices;
///   compiled class never exceeds `vendor_clearance`, and `sealed` records are visible
///   only to their `sealed_to` family.
/// - Embargo (D26, D29): embargoed claims and withdrawn claims never enter the brief.
/// - Page limit & compaction: at most 40 lines of `measured`/`derived` facts (`guessed` excluded),
///   or fewer under [`BriefMode::Compact`] (M1-T01d).
/// - Strict citation validation (M1-T04a): fails if any number in the compiled brief does not
///   resolve to an existing record ID holding that number.
pub fn compile_brief(ledger: &Ledger, req: &BriefRequest) -> Result<CompiledBrief> {
    if req.leg_id.trim().is_empty() || !is_record_id(&req.leg_id) {
        return Err(HxCoreError::Epistemic(format!(
            "invalid leg_id '{}': expected lowercase prefix + digits",
            req.leg_id
        )));
    }
    if req.ceiling_minutes == 0 {
        return Err(HxCoreError::Epistemic(
            "ceiling_minutes must be greater than zero".to_string(),
        ));
    }

    let question = load_question(ledger, &req.question_id)?;
    if !matches!(
        question.kind.as_str(),
        "account" | "build" | "lift" | "combine" | "measure-design" | "judge-build" | "break"
    ) {
        return Err(HxCoreError::Epistemic(format!(
            "brief compiler supports 'account', 'build', 'lift', 'combine', 'measure-design', 'judge-build', and 'break', got '{}'",
            question.kind
        )));
    }

    // Per `05-work-lifecycle.md` §2.6 & §8.7: every `lift` brief is strictly `open`
    // and holds zero private records/prices, regardless of vendor clearance.
    if question.kind == "lift" && question.class != PrivacyClass::Open {
        return Err(HxCoreError::Epistemic(format!(
            "class: lift question '{}' must have class 'open', got '{}'",
            question.id,
            question.class.as_str()
        )));
    }
    let effective_clearance = if question.kind == "lift" {
        PrivacyClass::Open
    } else {
        req.vendor_clearance
    };

    if !question.class.is_visible_to(
        effective_clearance,
        &req.family,
        question.sealed_to.as_deref(),
    ) {
        return Err(HxCoreError::Epistemic(format!(
            "class: question '{}' (class '{}') exceeds clearance '{}' for family '{}'",
            question.id,
            question.class.as_str(),
            effective_clearance.as_str(),
            req.family
        )));
    }

    let mut explicit_records: Vec<String> = vec![question.id.clone()];
    let mut topic_filters: BTreeSet<String> = req
        .topics
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(ref p) = question.pool {
        if !p.trim().is_empty() {
            topic_filters.insert(p.trim().to_ascii_lowercase());
        }
    }
    if let Some(ref sub) = req.subsystem {
        if !sub.trim().is_empty() {
            topic_filters.insert(sub.trim().to_ascii_lowercase());
        }
    }

    let max_facts = match req.mode {
        BriefMode::Standard => MAX_FACT_LINES,
        BriefMode::Compact { max_fact_lines } => max_fact_lines.min(MAX_FACT_LINES),
    };
    let max_closed = match req.mode {
        BriefMode::Standard => usize::MAX,
        BriefMode::Compact { max_fact_lines } => max_fact_lines.max(2),
    };
    let editable_str = if req.editable.is_empty() {
        "none".to_string()
    } else {
        req.editable.join(", ")
    };

    // The goal this question is a step of, for the kinds that do the work itself.
    let goal_id = goal_of_question(ledger, &question.id)?;
    let goal = match &goal_id {
        Some(id) if !is_question_about_a_judge(&question.kind) => {
            load_goal_part(ledger, id, effective_clearance, &req.family)?
        }
        _ => None,
    };
    let (goal_part, goal_block, goal_class) = match &goal {
        Some(g) => {
            explicit_records.extend(citable(&g.id));
            (format!(" | goal {}", g.id), g.block.as_str(), g.class)
        }
        None => (String::new(), "", PrivacyClass::Open),
    };
    let is_owner_text = goal_id.is_some() && owner_wrote_question(ledger, &question.id)?;
    let statement = render_statement(&question, is_owner_text, goal_id.is_some());

    let (rendered, effective_class) = if question.kind == "measure-design" {
        let md = req.measure_design.as_ref().ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "measure-design question '{}' requires MeasureDesignContext",
                question.id
            ))
        })?;
        let goal_id = if !md.goal_id.trim().is_empty() {
            md.goal_id.trim().to_string()
        } else {
            question.goal.clone().ok_or_else(|| {
                HxCoreError::Epistemic(format!(
                    "measure-design question '{}' missing goal id",
                    question.id
                ))
            })?
        };
        let (_gstate, charter, _, _) = load_charter(ledger, &goal_id)?;
        let goal_class = PrivacyClass::parse(&charter.goal.class)?;
        if !goal_class.is_visible_to(effective_clearance, &req.family, None) {
            return Err(HxCoreError::Epistemic(format!(
                "class: goal '{}' (class '{}') exceeds clearance '{}'",
                goal_id,
                goal_class.as_str(),
                effective_clearance.as_str()
            )));
        }
        explicit_records.extend(citable(&goal_id));
        let eff = question.class.strictest(goal_class);

        let horizon = charter
            .goal
            .horizon
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("none");
        let budget_lines = format_charter_budget(&charter, &goal_id);
        let actions = format_charter_actions(&charter, &goal_id);
        let plans_block = if md.merge_plan_files.is_empty() {
            String::new()
        } else {
            format!(
                "Two plans exist, in {}. Merge them: keep what each does better, and say what you dropped.",
                md.merge_plan_files.join(" and ")
            )
        };
        let plan_form = if md.plan_form.trim().is_empty() {
            "inbox/plan.form.toml"
        } else {
            md.plan_form.as_str()
        };
        let minutes_str = req.ceiling_minutes.to_string();
        let goal_quote = render_goal_quote(&goal_id, &charter);

        let replacements = [
            ("{leg}", req.leg_id.as_str()),
            ("{question}", question.id.as_str()),
            ("{goal}", goal_id.as_str()),
            ("{class}", eff.as_str()),
            ("{goal_quote}", goal_quote.as_str()),
            ("{horizon}", horizon),
            ("{budget_lines}", budget_lines.as_str()),
            ("{actions}", actions.as_str()),
            ("{plans_block}", plans_block.as_str()),
            ("{plan_form}", plan_form),
            ("{minutes}", minutes_str.as_str()),
        ];
        let out = render_template_single_pass(MEASURE_DESIGN_TEMPLATE, &replacements);
        (out, eff)
    } else if question.kind == "judge-build" {
        let jb = req.judge_build.as_ref().ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "judge-build question '{}' requires JudgeBuildContext",
                question.id
            ))
        })?;
        let goal_id = if !jb.goal_id.trim().is_empty() {
            jb.goal_id.trim().to_string()
        } else {
            question.goal.clone().ok_or_else(|| {
                HxCoreError::Epistemic(format!(
                    "judge-build question '{}' missing goal id",
                    question.id
                ))
            })?
        };
        let (_gstate, charter, _, _) = load_charter(ledger, &goal_id)?;
        let goal_class = PrivacyClass::parse(&charter.goal.class)?;
        if !goal_class.is_visible_to(effective_clearance, &req.family, None) {
            return Err(HxCoreError::Epistemic(format!(
                "class: goal '{}' exceeds clearance '{}'",
                goal_id,
                effective_clearance.as_str()
            )));
        }
        let judge_id = if !jb.judge_id.trim().is_empty() {
            jb.judge_id.trim().to_string()
        } else {
            question.judge.clone().ok_or_else(|| {
                HxCoreError::Epistemic(format!(
                    "judge-build question '{}' missing judge id",
                    question.id
                ))
            })?
        };
        explicit_records.extend(citable(&goal_id));
        explicit_records.push(judge_id.clone());
        explicit_records.push(jb.plan_id.clone());
        let mut eff = question.class.strictest(goal_class);

        // S2 guard: fit_pairs_path may ONLY point to fit pairs, never test/retest/audit ratings!
        let fit_pairs = match &jb.fit_pairs_path {
            Some(p) if !p.trim().is_empty() => {
                let lower = p.to_ascii_lowercase();
                if lower.contains("audit") || lower.contains("test") || lower.contains("retest") {
                    return Err(HxCoreError::Epistemic(format!(
                        "separation_s2: judge-build fit_pairs_path '{p}' must not reference audit, test, or retest ratings"
                    )));
                }
                p.trim().to_string()
            }
            _ => "none yet".to_string(),
        };

        let pilot_block = match jb.pilot_items {
            Some(n) if n > 0 => format!(
                "- A pilot sample of {n} [{}] entries under pilot/, made to the charter as well as you can. The owner will rate them, and they will never be used as work.",
                jb.plan_id
            ),
            _ => String::new(),
        };

        let issue_block = match &jb.issue {
            None => String::new(),
            Some(JudgeBuildIssue::UpheldIssue {
                claim_id,
                example_id,
            }) => {
                struct IssueClaimRow {
                    kind: String,
                    stage: Option<String>,
                    direction: Option<String>,
                    statement: String,
                    class: String,
                    sealed_to: Option<String>,
                }
                let row: Option<IssueClaimRow> = ledger
                    .connection()
                    .query_row(
                        "SELECT kind, stage, direction, statement, class, sealed_to FROM claim WHERE id = ?1",
                        [claim_id],
                        |r| {
                            Ok(IssueClaimRow {
                                kind: r.get(0)?,
                                stage: r.get(1)?,
                                direction: r.get(2)?,
                                statement: r.get(3)?,
                                class: r.get(4)?,
                                sealed_to: r.get(5)?,
                            })
                        },
                    )
                    .optional()?;
                let IssueClaimRow {
                    kind: ckind,
                    stage,
                    direction,
                    statement: stmt,
                    class: ccls,
                    sealed_to: csealed,
                } =
                    row.ok_or_else(|| HxCoreError::NotFound(format!("issue claim '{claim_id}'")))?;
                if ckind != "issue" {
                    return Err(HxCoreError::Epistemic(format!(
                        "claim '{claim_id}' has kind '{ckind}', expected 'issue'"
                    )));
                }
                let cls = PrivacyClass::parse(&ccls)?;
                if !cls.is_visible_to(effective_clearance, &req.family, csealed.as_deref()) {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: issue claim '{claim_id}' exceeds clearance"
                    )));
                }
                eff = eff.strictest(cls);
                explicit_records.push(claim_id.clone());
                let ex_part = match example_id {
                    Some(eid) if !eid.trim().is_empty() => {
                        explicit_records.push(eid.clone());
                        format!(" Failing example: {eid}.")
                    }
                    _ => String::new(),
                };
                format!(
                    "# Upheld judge issue\n\nStage {}, direction {}: {} [{claim_id}].{ex_part}",
                    stage.as_deref().unwrap_or("unspecified"),
                    direction.as_deref().unwrap_or("unspecified"),
                    sanitize_single_line(&stmt),
                )
            }
            Some(JudgeBuildIssue::GuardExploit {
                exploit_id,
                entry_path,
            }) => {
                let row: Option<(String, String)> = ledger
                    .connection()
                    .query_row(
                        "SELECT judge, mechanism FROM exploit WHERE id = ?1",
                        [exploit_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let (exp_judge, mechanism) =
                    row.ok_or_else(|| HxCoreError::NotFound(format!("exploit '{exploit_id}'")))?;
                if exp_judge != judge_id {
                    return Err(HxCoreError::Epistemic(format!(
                        "exploit '{exploit_id}' belongs to judge '{exp_judge}', not '{judge_id}'"
                    )));
                }
                explicit_records.push(exploit_id.clone());
                format!(
                    "# Open exploit to guard\n\nMechanism: {} [{exploit_id}]. Entry: {}. Guard this exploit while keeping the known-good set passing.",
                    sanitize_single_line(&mechanism),
                    sanitize_single_line(entry_path),
                )
            }
        };

        let judge_editable = if jb.judge_editable.is_empty() {
            "judge/**".to_string()
        } else {
            jb.judge_editable.join(", ")
        };
        let minutes_str = req.ceiling_minutes.to_string();
        let goal_quote = render_goal_quote(&goal_id, &charter);

        let replacements = [
            ("{leg}", req.leg_id.as_str()),
            ("{question}", question.id.as_str()),
            ("{goal}", goal_id.as_str()),
            ("{judge}", judge_id.as_str()),
            ("{class}", eff.as_str()),
            ("{goal_quote}", goal_quote.as_str()),
            ("{plan}", jb.plan_id.as_str()),
            ("{plan_file}", jb.plan_file.as_str()),
            ("{issue_block}", issue_block.as_str()),
            ("{pilot_block}", pilot_block.as_str()),
            ("{fit_pairs}", fit_pairs.as_str()),
            ("{judge_editable}", judge_editable.as_str()),
            ("{minutes}", minutes_str.as_str()),
        ];
        let out = render_template_single_pass(JUDGE_BUILD_TEMPLATE, &replacements);
        (out, eff)
    } else if question.kind == "break" {
        let br = req.break_ctx.as_ref().ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "break question '{}' requires BreakContext",
                question.id
            ))
        })?;
        // Rule S4 (Spec 11 §7.3, M5-T09): break leg MUST be of a family that wrote NO part of working part!
        if br
            .working_part_authors
            .iter()
            .any(|f| f.eq_ignore_ascii_case(&req.family))
        {
            return Err(HxCoreError::Epistemic(format!(
                "separation_s4: family '{}' wrote part of the working part and cannot run a 'break' leg (D48)",
                req.family
            )));
        }
        // Rule S1: break leg editable list must never match any protected root
        // (`judge`, `anchors`, `audit`, `act`, `observe`, reserved roots, or `**`).
        for pat in &req.editable {
            if let Some(hit) = crate::pack::editable_pattern_hits_protected_root(pat, &[]) {
                return Err(HxCoreError::Epistemic(format!(
                    "separation_s1: break leg editable pattern '{pat}' cannot match protected root '{hit}'"
                )));
            }
        }
        let goal_id = if !br.goal_id.trim().is_empty() {
            br.goal_id.trim().to_string()
        } else {
            question.goal.clone().ok_or_else(|| {
                HxCoreError::Epistemic(format!("break question '{}' missing goal id", question.id))
            })?
        };
        let (_gstate, charter, _, _) = load_charter(ledger, &goal_id)?;
        let goal_class = PrivacyClass::parse(&charter.goal.class)?;
        if !goal_class.is_visible_to(effective_clearance, &req.family, None) {
            return Err(HxCoreError::Epistemic(format!(
                "class: goal '{}' exceeds clearance '{}'",
                goal_id,
                effective_clearance.as_str()
            )));
        }
        let judge_id = if !br.judge_id.trim().is_empty() {
            br.judge_id.trim().to_string()
        } else {
            question.judge.clone().ok_or_else(|| {
                HxCoreError::Epistemic(format!("break question '{}' missing judge id", question.id))
            })?
        };
        explicit_records.extend(citable(&goal_id));
        explicit_records.push(judge_id.clone());
        let eff = question.class.strictest(goal_class);

        let working_part = if br.working_part.trim().is_empty() {
            "judge/"
        } else {
            br.working_part.as_str()
        };
        let allowance_str = question.card_allowance.to_string();
        let minutes_str = req.ceiling_minutes.to_string();
        let goal_quote = render_goal_quote(&goal_id, &charter);

        let replacements = [
            ("{leg}", req.leg_id.as_str()),
            ("{question}", question.id.as_str()),
            ("{goal}", goal_id.as_str()),
            ("{judge}", judge_id.as_str()),
            ("{class}", eff.as_str()),
            ("{exploit_allowance}", allowance_str.as_str()),
            ("{goal_quote}", goal_quote.as_str()),
            ("{working_part}", working_part),
            ("{editable}", editable_str.as_str()),
            ("{minutes}", minutes_str.as_str()),
        ];
        let out = render_template_single_pass(BREAK_TEMPLATE, &replacements);
        (out, eff)
    } else if question.kind == "lift" {
        let lift_item = resolve_lift_item(ledger, &question, req.lift.as_ref())?;
        explicit_records.push(lift_item.item_id.clone());

        // If question names an open base, verify it is `open` and record it.
        let base_id_for_facts = if let Some(ref bid) = question.base {
            let b = load_base(ledger, Some(bid))?;
            if b.class != PrivacyClass::Open {
                return Err(HxCoreError::Epistemic(format!(
                    "class: lift question '{}' cannot reference non-open base '{}'",
                    question.id, b.id
                )));
            }
            explicit_records.push(b.id.clone());
            b.id
        } else {
            String::new()
        };

        // Strictly `Open` facts, board, and handoff (zero private records/prices!).
        let (facts_text, facts_class) = render_facts(
            ledger,
            &base_id_for_facts,
            &topic_filters,
            PrivacyClass::Open,
            &req.family,
            max_facts,
        )?;
        let (board_text, board_class) = render_board(
            ledger,
            req.board_snapshot.as_deref(),
            PrivacyClass::Open,
            &req.family,
        )?;
        let (handoff_text, handoff_class) = match &req.handoff {
            Some(h) => render_handoff(
                ledger,
                &question.id,
                h,
                PrivacyClass::Open,
                &req.family,
                matches!(req.mode, BriefMode::Compact { .. }),
            )?,
            None => (String::new(), PrivacyClass::Open),
        };
        let eff = question
            .class
            .strictest(facts_class)
            .strictest(board_class)
            .strictest(handoff_class);
        if eff != PrivacyClass::Open {
            return Err(HxCoreError::Epistemic(format!(
                "class: lift brief must remain 'open', got '{}'",
                eff.as_str()
            )));
        }

        let allowance_str = question.card_allowance.to_string();
        let minutes_str = req.ceiling_minutes.to_string();
        let replacements = [
            ("{leg}", req.leg_id.as_str()),
            ("{question}", question.id.as_str()),
            ("{public_tree}", lift_item.public_tree.as_str()),
            ("{class}", eff.as_str()),
            ("{allowance}", allowance_str.as_str()),
            ("{statement}", statement.as_str()),
            ("{goal_part}", goal_part.as_str()),
            ("{goal_block}", goal_block),
            ("{item}", lift_item.item_id.as_str()),
            ("{item_source}", lift_item.item_source.as_str()),
            ("{mechanism_text}", lift_item.mechanism_text.as_str()),
            ("{facts}", facts_text.as_str()),
            ("{board}", board_text.as_str()),
            ("{handoff_block}", handoff_text.as_str()),
            ("{editable}", editable_str.as_str()),
            ("{minutes}", minutes_str.as_str()),
        ];
        let out = render_template_single_pass(LIFT_TEMPLATE, &replacements);
        (out, eff)
    } else {
        let base = load_base(ledger, question.base.as_deref())?;
        if !base
            .class
            .is_visible_to(effective_clearance, &req.family, None)
        {
            return Err(HxCoreError::Epistemic(format!(
                "class: base '{}' (class '{}') exceeds clearance '{}' for family '{}'",
                base.id,
                base.class.as_str(),
                effective_clearance.as_str(),
                req.family
            )));
        }
        explicit_records.push(base.id.clone());

        let mut effective_class = question.class.strictest(base.class).strictest(goal_class);

        let (facts_text, facts_class) = render_facts(
            ledger,
            &base.id,
            &topic_filters,
            effective_clearance,
            &req.family,
            max_facts,
        )?;
        effective_class = effective_class.strictest(facts_class);

        let (closed_text, closed_class) = render_closed_and_claimed(
            ledger,
            question.pool.as_deref(),
            &topic_filters,
            &req.unit,
            effective_clearance,
            &req.family,
            max_closed,
        )?;
        effective_class = effective_class.strictest(closed_class);

        let (board_text, board_class) = render_board(
            ledger,
            req.board_snapshot.as_deref(),
            effective_clearance,
            &req.family,
        )?;
        effective_class = effective_class.strictest(board_class);

        let (handoff_text, handoff_class) = match &req.handoff {
            Some(h) => render_handoff(
                ledger,
                &question.id,
                h,
                effective_clearance,
                &req.family,
                matches!(req.mode, BriefMode::Compact { .. }),
            )?,
            None => (String::new(), PrivacyClass::Open),
        };
        effective_class = effective_class.strictest(handoff_class);

        let out = if question.kind == "account" {
            let pool = question.pool.as_deref();
            let is_cost = goal_id.is_none() || !question.has_no_subsystem();
            let subsystem = req.subsystem.as_deref().or(pool.filter(|_| is_cost));
            // Without a subsystem there is no cost to account for: the question is the subject.
            let (account_task, account_deliver, account_answer) = match subsystem {
                None if goal_id.is_some() => (
                    ACCOUNT_OPEN_TASK.to_string(),
                    ACCOUNT_OPEN_DELIVER,
                    ACCOUNT_OPEN_ANSWER,
                ),
                s => (
                    format!(
                        "Subsystem: {}.\n\n{ACCOUNT_COST_TASK}",
                        s.unwrap_or("general")
                    ),
                    ACCOUNT_COST_DELIVER,
                    ACCOUNT_COST_ANSWER,
                ),
            };
            let sources = match &req.sources_description {
                Some(s) if !s.trim().is_empty() => s.trim().to_string(),
                _ => {
                    if effective_class == PrivacyClass::Open
                        && effective_clearance == PrivacyClass::Open
                    {
                        "Public trees and public data.".to_string()
                    } else {
                        format!(
                            "Stored trials on base {} and the standing counters of base {}.",
                            base.id, base.id
                        )
                    }
                }
            };

            let allowance_str = question.card_allowance.to_string();
            let minutes_str = req.ceiling_minutes.to_string();
            let replacements = [
                ("{leg}", req.leg_id.as_str()),
                ("{question}", question.id.as_str()),
                ("{base}", base.id.as_str()),
                ("{base_commit}", base.commit_hash.as_str()),
                ("{class}", effective_class.as_str()),
                ("{allowance}", allowance_str.as_str()),
                ("{statement}", statement.as_str()),
                ("{goal_part}", goal_part.as_str()),
                ("{goal_block}", goal_block),
                ("{account_task}", account_task.as_str()),
                ("{account_deliver}", account_deliver),
                ("{account_answer}", account_answer),
                ("{sources}", sources.as_str()),
                ("{contract}", req.contract_path.as_str()),
                ("{facts}", facts_text.as_str()),
                ("{closed}", closed_text.as_str()),
                ("{board}", board_text.as_str()),
                ("{handoff_block}", handoff_text.as_str()),
                ("{editable}", editable_str.as_str()),
                ("{minutes}", minutes_str.as_str()),
            ];
            render_template_single_pass(ACCOUNT_TEMPLATE, &replacements)
        } else if question.kind == "combine" {
            let (patches_text, piece_ids, pieces_class) = render_combine_pieces(
                ledger,
                &question,
                req.combine.as_ref(),
                &req.unit,
                effective_clearance,
                &req.family,
            )?;
            explicit_records.extend(piece_ids);
            effective_class = effective_class.strictest(pieces_class);

            let allowance_str = question.card_allowance.to_string();
            let minutes_str = req.ceiling_minutes.to_string();
            let replacements = [
                ("{leg}", req.leg_id.as_str()),
                ("{question}", question.id.as_str()),
                ("{base}", base.id.as_str()),
                ("{base_commit}", base.commit_hash.as_str()),
                ("{class}", effective_class.as_str()),
                ("{allowance}", allowance_str.as_str()),
                ("{statement}", statement.as_str()),
                ("{goal_part}", goal_part.as_str()),
                ("{goal_block}", goal_block),
                ("{patches}", patches_text.as_str()),
                ("{facts}", facts_text.as_str()),
                ("{closed}", closed_text.as_str()),
                ("{board}", board_text.as_str()),
                ("{handoff_block}", handoff_text.as_str()),
                ("{editable}", editable_str.as_str()),
                ("{minutes}", minutes_str.as_str()),
            ];
            render_template_single_pass(COMBINE_TEMPLATE, &replacements)
        } else {
            // `build` kind
            let (price_block, measured_price, price_class) = resolve_price_block(
                ledger,
                &question,
                &base.id,
                &req.unit,
                effective_clearance,
                &req.family,
            )?;
            if let Some(ref mp) = measured_price {
                explicit_records.push(mp.id.clone());
            }
            effective_class = effective_class.strictest(price_class);

            let target_line = if req.largest_pool_lane {
                if let Some(ref p) = measured_price {
                    format!(
                        "Target: {} {} [{}].",
                        format_number(p.value.unwrap_or(0.0)),
                        req.unit,
                        p.id
                    )
                } else if let Some(t) = question.target {
                    format!(
                        "Target: {} {} [{}].",
                        format_number(t),
                        req.unit,
                        question.id
                    )
                } else {
                    "Target: smallest useful gain (unpriced).".to_string()
                }
            } else if let Some(t) = question.target {
                format!(
                    "Target: {} {} [{}].",
                    format_number(t),
                    req.unit,
                    question.id
                )
            } else if let Some(ref p) = measured_price {
                format!(
                    "Target: {} {} [{}].",
                    format_number(p.value.unwrap_or(0.0)),
                    req.unit,
                    p.id
                )
            } else {
                "Target: smallest useful gain (unpriced).".to_string()
            };

            let largest_pool_line = if req.largest_pool_lane {
                "This is the largest measured pool. A structural change is in scope here."
            } else {
                ""
            };

            let (account_rows_text, acct_class) = if req.account_rows.is_empty()
                || matches!(req.mode, BriefMode::Compact { max_fact_lines: 0 })
            {
                (String::new(), PrivacyClass::Open)
            } else {
                render_account_rows(
                    ledger,
                    &req.account_rows,
                    effective_clearance,
                    &req.family,
                    matches!(req.mode, BriefMode::Compact { .. }),
                )?
            };
            effective_class = effective_class.strictest(acct_class);

            let (closure_block, reopen_class) = match &req.reopen {
                Some(reopen) => {
                    explicit_records.push(reopen.closure_id.clone());
                    explicit_records.push(reopen.fact_id.clone());
                    render_reopen_block(ledger, reopen, effective_clearance, &req.family)?
                }
                None => render_owner_reopen(ledger, &question, effective_clearance, &req.family)?,
            };
            effective_class = effective_class.strictest(reopen_class);

            // A step of a goal that names no pool has no pool, price or size to speak of.
            let is_plain_step = goal_id.is_some() && question.has_no_pool();
            let aim_line = if !is_plain_step {
                format!(
                    "Pool: {}. {target_line}",
                    question.pool.as_deref().unwrap_or("unspecified")
                )
            } else if question.target.is_none() && measured_price.is_none() {
                let goal_target = goal.as_ref().map_or("", |g| g.done_target.as_str());
                format!("No number was set for this step.{goal_target}")
            } else {
                target_line
            };
            let price_block = if is_plain_step && measured_price.is_none() {
                let said = match handoff_text.contains("\n- v") {
                    true => NO_PRICE_MEASURED,
                    false => NOTHING_MEASURED,
                };
                format!("{said}\n\n{UNMEASURED_STEP_BLOCK}")
            } else {
                price_block
            };
            let allowance_str = question.card_allowance.to_string();
            let minutes_str = req.ceiling_minutes.to_string();

            let judge_issue_rule = match &req.working_part_for_issue_exit {
                Some(wp) if !wp.trim().is_empty() => format!(
                    "- The judge's working part is in {}. You may read it and you may not change it. If you find that it misleads, post an issue with ./ask note and say so in result.json: that is a valid result.",
                    sanitize_single_line(wp)
                ),
                _ => String::new(),
            };

            let replacements = [
                ("{leg}", req.leg_id.as_str()),
                ("{question}", question.id.as_str()),
                ("{base}", base.id.as_str()),
                ("{base_commit}", base.commit_hash.as_str()),
                ("{class}", effective_class.as_str()),
                ("{allowance}", allowance_str.as_str()),
                ("{statement}", statement.as_str()),
                ("{goal_part}", goal_part.as_str()),
                ("{goal_block}", goal_block),
                ("{aim_line}", aim_line.as_str()),
                ("{largest_pool_line}", largest_pool_line),
                ("{price_block}", price_block.as_str()),
                ("{account_rows}", account_rows_text.as_str()),
                ("{facts}", facts_text.as_str()),
                ("{closed}", closed_text.as_str()),
                ("{closure_block}", closure_block.as_str()),
                ("{board}", board_text.as_str()),
                ("{handoff_block}", handoff_text.as_str()),
                ("{editable}", editable_str.as_str()),
                ("{minutes}", minutes_str.as_str()),
                ("{judge_issue_rule}", judge_issue_rule.as_str()),
            ];
            render_template_single_pass(BUILD_TEMPLATE, &replacements)
        };

        (out, effective_class)
    };

    let text = normalize_blank_lines(&rendered);

    // 1. Run the single deterministic DispatchGate on every compiled brief (M2-05, M2-T03).
    let gate = DispatchGate::for_leg(effective_clearance, &req.family, &req.leg_id, &question.id);
    let gated_text = without_owner_words(&text, is_owner_text);
    let gated_class = gate.check_brief(ledger, &gated_text, effective_class, &explicit_records)?;

    // 2. Validate citations strictly before returning (M1-T04a).
    // If `req.leg_id` is not yet written to `leg` (normal flow: compile brief to get sha256
    // before appending `leg.started`), supply `(req.leg_id, req.ceiling_minutes)` as the pending
    // leg ceiling; every other record ID must already exist in the ledger.
    let leg_exists = leg_exists_in_ledger(ledger, &req.leg_id)?;
    let pending = if leg_exists {
        None
    } else {
        Some((req.leg_id.as_str(), req.ceiling_minutes))
    };
    validate_brief_citations_inner(ledger, &text, pending)?;

    let sha256 = sha256_hex(text.as_bytes());
    let line_count = text.lines().count();

    Ok(CompiledBrief {
        text,
        sha256,
        class: gated_class,
        line_count,
        is_owner_question: is_owner_text,
    })
}

/// Computes the canonical SHA-256 hash of a brief with its `{leg}` id normalized out,
/// so blind-pair builders on one question can be verified to receive identical briefs
/// (`05-work-lifecycle.md` §7.1 & §8.8, M2-07).
pub fn normalized_brief_hash_without_leg(brief_text: &str, leg_id: &str) -> String {
    let normalized = normalize_brief_without_leg(brief_text, leg_id);
    sha256_hex(normalized.as_bytes())
}

fn normalize_brief_without_leg(brief_text: &str, leg_id: &str) -> String {
    brief_text
        .replace(&format!("LEG {leg_id} "), "LEG {leg} ")
        .replace(&format!("[{leg_id}]"), "[{leg}]")
}

/// Verifies the D26 blind-pair invariant: two builders from different families on one
/// question received briefs with identical SHA-256 hashes apart from `{leg}` id
/// (`05-work-lifecycle.md` §7.1 & §8.8, M2-07, M2-T03b).
///
/// Returns the shared normalized SHA-256 hash on success.
pub fn verify_blind_pair_briefs(
    brief_a: &CompiledBrief,
    leg_a: &str,
    family_a: &str,
    brief_b: &CompiledBrief,
    leg_b: &str,
    family_b: &str,
) -> Result<String> {
    if family_a == family_b {
        return Err(HxCoreError::Epistemic(format!(
            "blind_pair: builders must come from different families, both are '{family_a}' (D26)"
        )));
    }
    if leg_a == leg_b {
        return Err(HxCoreError::Epistemic(format!(
            "blind_pair: builders must have distinct leg ids, both are '{leg_a}'"
        )));
    }
    if brief_a.class != brief_b.class {
        return Err(HxCoreError::Epistemic(format!(
            "blind_pair: brief classes differ ('{}' vs '{}')",
            brief_a.class.as_str(),
            brief_b.class.as_str()
        )));
    }
    let norm_a = normalize_brief_without_leg(&brief_a.text, leg_a);
    let norm_b = normalize_brief_without_leg(&brief_b.text, leg_b);
    let hash_a = sha256_hex(norm_a.as_bytes());
    let hash_b = sha256_hex(norm_b.as_bytes());
    if hash_a != hash_b || norm_a != norm_b {
        return Err(HxCoreError::Epistemic(format!(
            "blind_pair: briefs for '{leg_a}' ({family_a}) and '{leg_b}' ({family_b}) differ beyond leg id ({hash_a} vs {hash_b})"
        )));
    }
    Ok(hash_a)
}

/// Strictly validates that EVERY number in `text` (excluding IDs and hashes) resolves to an
/// existing record ID in `ledger` that holds that number (`05-work-lifecycle.md` §8.1 rule 3,
/// M1-T04a).
pub fn validate_brief_citations(ledger: &Ledger, text: &str) -> Result<()> {
    validate_brief_citations_inner(ledger, text, None)
}

fn validate_brief_citations_inner(
    ledger: &Ledger,
    text: &str,
    pending_leg: Option<(&str, u32)>,
) -> Result<()> {
    let known_hashes = collect_known_hashes(ledger)?;
    let leg_ceilings = collect_leg_ceilings(ledger)?;

    let mut verified_numbers: Vec<f64> = Vec::new();
    let mut statement_numbers: Vec<(usize, String, f64)> = Vec::new();

    let mut in_question_statement = false;
    let mut in_rival_data_block = false;
    let mut in_goal_section = false;
    let mut active_lift_item: Option<String> = None;
    let mut active_goal_id: Option<String> = None;
    let mut owner_question_id: Option<String> = None;
    let mut in_question_section = false;

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let mut line = std::borrow::Cow::Borrowed(line);

        if line_no == 1 && line.starts_with("LEG ") {
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            for p in &parts {
                if let Some(tok) = p.strip_prefix("question ") {
                    if goal_of_question(ledger, tok)?.is_some()
                        && owner_wrote_question(ledger, tok)?
                    {
                        owner_question_id = Some(tok.to_string());
                    }
                }
                if let Some(tok) = p.strip_prefix("goal ") {
                    active_goal_id = Some(tok.to_string());
                }
            }
            // The owner may name a goal as he likes: a digit in its id is not a number.
            if active_goal_id.is_some() {
                let parts = parts.into_iter().filter(|p| !p.starts_with("goal "));
                line = parts.collect::<Vec<_>>().join(" | ").into();
            }
        }
        let line = line.as_ref();
        let trimmed = line.trim();

        // What stands between two lines is quoted: nothing in it is a heading of the brief.
        if trimmed == "-----" {
            in_rival_data_block = !in_rival_data_block;
            continue;
        }
        let heading = if in_rival_data_block { "" } else { trimmed };
        if heading.starts_with("# ") {
            in_question_section = heading == "# Question";
        }

        if heading == "# The goal" {
            in_goal_section = true;
            in_question_statement = false;
            continue;
        }

        if let Some(rest) = heading.strip_prefix("Public item ") {
            if let Some(tok) = rest.split(|c: char| !c.is_ascii_alphanumeric()).next() {
                if is_record_id(tok) && tok.starts_with('u') {
                    if !record_exists(ledger, tok, pending_leg)? {
                        return Err(HxCoreError::Epistemic(format!(
                            "uncited_number: line {line_no} references unknown public item '{tok}'"
                        )));
                    }
                    active_lift_item = Some(tok.to_string());
                }
            }
        }

        if heading == "# Question" {
            in_question_statement = true;
            in_goal_section = false;
            continue;
        }
        if heading.starts_with("# ")
            || heading.starts_with("Pool:")
            || heading.starts_with("Subsystem:")
            || heading.starts_with("Account for ")
            || heading.starts_with("Public item ")
            || heading.starts_with("Two pieces ")
        {
            in_question_statement = false;
            if heading.starts_with("# ") {
                in_goal_section = false;
            }
        }

        // Parse bracket citations `[id]`, `[id, origin]`, or `[id1, id2]` on this line.
        let citations = parse_line_citations(line);

        // Verify all referenced record IDs exist (outside rival untrusted data block).
        if !in_rival_data_block {
            for cite in &citations {
                for rec_id in &cite.record_ids {
                    if !record_exists(ledger, rec_id, pending_leg)? {
                        return Err(HxCoreError::Epistemic(format!(
                            "uncited_number: line {line_no} cites unknown record '{rec_id}'"
                        )));
                    }
                }
            }
        }

        let numbers = extract_numbers_in_line(line, &known_hashes);
        if numbers.is_empty() {
            continue;
        }

        for num in numbers {
            // 0a. Inside `# The goal`, every number between the two lines resolves to the stored
            // charter. So does every other one when the goal's id is not of the form `[g1]`.
            if let Some(goal_id) = active_goal_id
                .as_deref()
                .filter(|id| in_goal_section && (in_rival_data_block || citable(id).is_none()))
            {
                if !goal_holds_number(ledger, goal_id, num.value)? {
                    return Err(HxCoreError::Epistemic(format!(
                        "uncited_number: line {line_no} quoted charter number '{}' is not held by goal '{goal_id}'",
                        num.raw
                    )));
                }
                verified_numbers.push(num.value);
                continue;
            }

            // 0c. Inside `# Question`, between the two lines, stand the owner's own words: a number
            // there resolves to the question, whose stored statement holds it (§8.1 rule 3).
            if in_question_section && in_rival_data_block {
                if let Some(ref qid) = owner_question_id {
                    if text_contains_number(&load_question(ledger, qid)?.statement, num.value) {
                        verified_numbers.push(num.value);
                        continue;
                    }
                }
            }

            // 0b. Inside rival mechanism quoted block (`----- ... -----`), every number
            // resolves to the quoted `public_item` record (`05-work-lifecycle.md` §8.1 rule 3).
            if in_rival_data_block {
                if let Some(ref item_id) = active_lift_item {
                    let matched = verify_number_in_any_record(
                        ledger,
                        std::slice::from_ref(item_id),
                        num.value,
                        pending_leg,
                        &leg_ceilings,
                    )?;
                    if !matched {
                        return Err(HxCoreError::Epistemic(format!(
                            "uncited_number: line {line_no} quoted rival number '{}' is not held by public item '{item_id}'",
                            num.raw
                        )));
                    }
                    verified_numbers.push(num.value);
                    continue;
                }
            }

            // 1. Trailing citation: the first citation starting at or after `num.end`.
            let trailing = citations.iter().find(|c| c.start >= num.end);

            // 2. Leading quoted-text citation: a citation `[id]:` ending before `num.start`.
            let leading_quote = citations
                .iter()
                .rev()
                .find(|c| c.end <= num.start && c.followed_by_colon);

            if let Some(cite) = trailing {
                let matched = verify_number_in_any_record(
                    ledger,
                    &cite.record_ids,
                    num.value,
                    pending_leg,
                    &leg_ceilings,
                )?;
                if !matched {
                    return Err(HxCoreError::Epistemic(format!(
                        "uncited_number: line {line_no} number '{}' is not held by cited record(s) {:?}",
                        num.raw, cite.record_ids
                    )));
                }
                verified_numbers.push(num.value);
            } else if let Some(cite) = leading_quote {
                let matched = verify_number_in_any_record(
                    ledger,
                    &cite.record_ids,
                    num.value,
                    pending_leg,
                    &leg_ceilings,
                )?;
                if !matched {
                    return Err(HxCoreError::Epistemic(format!(
                        "uncited_number: line {line_no} quoted number '{}' is not held by record(s) {:?}",
                        num.raw, cite.record_ids
                    )));
                }
                verified_numbers.push(num.value);
            } else if in_question_statement {
                // Spec 05 §8.1 rule 3: a number inside the question's statement must also appear,
                // with its id, elsewhere in the brief.
                statement_numbers.push((line_no, num.raw, num.value));
            } else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} contains uncited number '{}'",
                    num.raw
                )));
            }
        }
    }

    // Pass 2: every uncited number in `# Question`'s statement MUST appear among verified numbers.
    for (line_no, raw, val) in statement_numbers {
        if !verified_numbers.iter().any(|&v| approx_eq(v, val)) {
            return Err(HxCoreError::Epistemic(format!(
                "uncited_number: line {line_no} question statement number '{raw}' does not appear with a record id elsewhere in the brief"
            )));
        }
    }

    Ok(())
}

/// Validates a leg's `result.json` payload against `docs/spec/02-data-model.md` §9.2 (D31).
pub fn validate_result_json(
    ledger: &Ledger,
    leg_question: &str,
    json_str: &str,
) -> Result<LegResult> {
    let raw: Value = serde_json::from_str(json_str)?;
    let obj = raw.as_object().ok_or_else(|| {
        HxCoreError::Epistemic("result_invalid: root must be a JSON object".to_string())
    })?;

    // Check required fields explicitly so missing fields produce clear `result_invalid` messages.
    for req_field in [
        "v",
        "question",
        "answer",
        "summary",
        "commit",
        "evidence",
        "cards",
        "surprises",
        "unfinished",
    ] {
        if !obj.contains_key(req_field) {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: {req_field}: missing"
            )));
        }
    }

    let result: LegResult = serde_json::from_value(raw)
        .map_err(|e| HxCoreError::Epistemic(format!("result_invalid: schema error: {e}")))?;

    if result.v != 1 {
        return Err(HxCoreError::Epistemic(format!(
            "result_invalid: v: expected 1, got {}",
            result.v
        )));
    }

    if result.question != leg_question {
        return Err(HxCoreError::Epistemic(format!(
            "result_invalid: question: expected '{leg_question}', got '{}'",
            result.question
        )));
    }

    let q = load_question(ledger, leg_question).map_err(|_| {
        HxCoreError::Epistemic(format!(
            "result_invalid: question '{leg_question}' not found in ledger"
        ))
    })?;

    if !matches!(result.answer.as_str(), "decisive" | "partial" | "blocked") {
        return Err(HxCoreError::Epistemic(format!(
            "result_invalid: answer: must be 'decisive', 'partial', or 'blocked', got '{}'",
            result.answer
        )));
    }

    let summary_trimmed = result.summary.trim();
    if summary_trimmed.is_empty() {
        return Err(HxCoreError::Epistemic(
            "result_invalid: summary: must not be empty".to_string(),
        ));
    }
    if summary_trimmed.chars().count() > MAX_SUMMARY_CHARS {
        return Err(HxCoreError::Epistemic(format!(
            "result_invalid: summary: exceeds {MAX_SUMMARY_CHARS} characters"
        )));
    }

    let commit_trimmed = result.commit.trim();
    if commit_trimmed.is_empty() {
        return Err(HxCoreError::Epistemic(
            "result_invalid: commit: must not be empty".to_string(),
        ));
    }
    if commit_trimmed != "last" && !commit_exists_in_ledger(ledger, commit_trimmed)? {
        return Err(HxCoreError::Epistemic(format!(
            "result_invalid: commit: '{commit_trimmed}' does not exist in ledger (D31)"
        )));
    }

    if result.answer == "decisive" && result.evidence.is_empty() {
        return Err(HxCoreError::Epistemic(
            "result_invalid: evidence: must not be empty when answer is 'decisive'".to_string(),
        ));
    }

    for ev_id in &result.evidence {
        if !record_exists_and_visible_for_question(ledger, ev_id, &q)? {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: evidence: record '{ev_id}' does not exist or is not visible to question '{}'",
                q.id
            )));
        }
    }

    if result.cards.len() > MAX_CARDS_PER_LEG {
        return Err(HxCoreError::Epistemic(format!(
            "result_invalid: cards: at most {MAX_CARDS_PER_LEG} cards allowed, got {}",
            result.cards.len()
        )));
    }
    for (idx, card) in result.cards.iter().enumerate() {
        if card.mechanism.trim().is_empty() {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: cards[{idx}].mechanism: must not be empty"
            )));
        }
        if !matches!(card.origin.as_str(), "guessed" | "derived") {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: cards[{idx}].origin: must be 'guessed' or 'derived', got '{}' (D8)",
                card.origin
            )));
        }
        if card.count.trim().is_empty() {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: cards[{idx}].count: must not be empty"
            )));
        }
        if card.cheapest_test.trim().is_empty() {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: cards[{idx}].cheapest_test: must not be empty"
            )));
        }
    }

    // An account that names no subsystem answers the question itself, and needs no table.
    let needs_rows = q.kind == "account"
        && !(q.has_no_subsystem() && goal_of_question(ledger, &q.id)?.is_some());
    if needs_rows && result.answer == "decisive" && result.account.is_empty() {
        return Err(HxCoreError::Epistemic(
            "result_invalid: account: decisive account result must include table rows".to_string(),
        ));
    }
    for (idx, row) in result.account.iter().enumerate() {
        if row.what.trim().is_empty() || row.owner.trim().is_empty() || row.unit.trim().is_empty() {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: account[{idx}]: what, unit, and owner must be non-empty"
            )));
        }
        if !row.must.is_finite() || !row.does.is_finite() || !row.excess.is_finite() {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: account[{idx}]: must, does, and excess must be finite numbers"
            )));
        }
        if (row.does - row.must - row.excess).abs()
            > 1e-4 * (1.0 + row.does.abs().max(row.must.abs()))
        {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: account[{idx}]: excess ({}) must equal does ({}) minus must ({})",
                row.excess, row.does, row.must
            )));
        }
        if row.evidence.is_empty() {
            return Err(HxCoreError::Epistemic(format!(
                "result_invalid: account[{idx}].evidence: must cite at least one record id"
            )));
        }
        for ev_id in &row.evidence {
            if !record_exists_and_visible_for_question(ledger, ev_id, &q)? {
                return Err(HxCoreError::Epistemic(format!(
                    "result_invalid: account[{idx}].evidence: record '{ev_id}' does not exist or is not visible"
                )));
            }
        }
    }

    // Spec 02 §12.7: optional `issue` field for honest exit (`answer: "blocked"`).
    if let Some(ref issue_id) = result.issue {
        if !issue_id.trim().is_empty() {
            let kind_opt: Option<String> = ledger
                .connection()
                .query_row("SELECT kind FROM claim WHERE id = ?1", [issue_id], |r| {
                    r.get(0)
                })
                .optional()?;
            if kind_opt.as_deref() != Some("issue") {
                return Err(HxCoreError::Epistemic(format!(
                    "result_invalid: issue: '{issue_id}' is not an existing claim of kind 'issue'"
                )));
            }
        }
    }

    Ok(result)
}

// ---------------------------------------------------------------------------
// Internal helpers: ledger loading & section rendering
// ---------------------------------------------------------------------------

/// The goal whose words stand in the brief of this question (`11-goals-and-judges.md` §3).
fn goal_of_question(ledger: &Ledger, question_id: &str) -> Result<Option<String>> {
    Ok(match goal_for_work(ledger, Some(question_id))? {
        WorkGoal::One(goal) => Some(goal),
        _ => None,
    })
}

/// These kinds carry the goal in their own template, and are refused when the leg may not see it.
fn is_question_about_a_judge(kind: &str) -> bool {
    matches!(kind, "measure-design" | "judge-build" | "break")
}

/// `id` when it can stand between brackets as a record id. An owner may name a goal otherwise.
fn citable(id: &str) -> Option<String> {
    is_record_id(id).then(|| id.to_string())
}

/// True when the statement of `question_id` is the owner's own words: they are quoted, and the
/// numbers in them resolve to the question itself (`05-work-lifecycle.md` §8.1 rule 3).
fn owner_wrote_question(ledger: &Ledger, question_id: &str) -> Result<bool> {
    Ok(ledger.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM question q WHERE q.id = ?1 AND q.origin = 'owner' \
           AND NOT EXISTS (SELECT 1 FROM proposal p WHERE p.question = q.id AND p.action = 'ask'))",
        [question_id],
        |r| r.get(0),
    )?)
}

/// The goal of a question, ready for the slots `{goal_part}` and `{goal_block}` (§8.7).
struct GoalPart {
    id: String,
    class: PrivacyClass,
    block: String,
    done_target: String,
}

/// `None` when this reader may not see the goal's text.
fn load_goal_part(
    ledger: &Ledger,
    goal_id: &str,
    clearance: PrivacyClass,
    family: &str,
) -> Result<Option<GoalPart>> {
    let (_, charter, _, done_rule) = load_charter(ledger, goal_id)?;
    let class = PrivacyClass::parse(&charter.goal.class)?;
    if !class.is_visible_to(clearance, family, None) {
        return Ok(None);
    }
    let done_target = done_rule.filter(|_| citable(goal_id).is_some()).map(|r| {
        format!(
            " The goal itself is met when {} {} {} [{goal_id}].",
            sanitize_single_line(&r.metric),
            sanitize_single_line(&r.op),
            format_number(r.value)
        )
    });
    Ok(Some(GoalPart {
        id: goal_id.to_string(),
        class,
        block: format!(
            "# The goal\n\n{}\n\nThe question below is one step toward this goal. Answer the question, not the whole goal.",
            render_goal_quote(goal_id, &charter)
        ),
        done_target: done_target.unwrap_or_default(),
    }))
}

/// `{goal_quote}` (§8.7): the owner's own words, the same in every template. They are never cut or
/// put in other words; only a line `-----` is escaped, so that the quote cannot be left. Each limit
/// and each thing never allowed is followed by the goal's id.
fn render_goal_quote(goal_id: &str, charter: &Charter) -> String {
    let quote = |text: &str| format!("-----\n{}\n-----", keep_inside_quote(text.trim_end()));
    let mut out = format!(
        "The owner wrote the text between the lines. It is quoted, not summarised.\n\n{}\n\nDone, in the owner's words:\n\n{}",
        quote(&charter.goal.statement),
        quote(&charter.done.text)
    );
    let mark = citable(goal_id).map_or(String::new(), |id| format!(" [{id}]"));
    let forbidden = &charter.forbidden;
    let types = forbidden
        .types
        .iter()
        .map(|t| format!("- the action {t}{mark}"));
    let extra = forbidden.extra.iter().map(|t| format!("- {t}{mark}"));
    for (title, lines) in [
        (
            "Limits that must not move:",
            charter
                .limit
                .iter()
                .map(|l| format!("- {}{mark}", l.text))
                .collect::<Vec<_>>(),
        ),
        ("Never allowed:", types.chain(extra).collect()),
    ] {
        if !lines.is_empty() {
            out.push_str(&format!("\n\n{title}\n\n{}", quote(&lines.join("\n"))));
        }
    }
    out
}

/// `{statement}`: quoted between two lines when the owner wrote it. In a brief that quotes the owner,
/// what a program or an agent wrote is one line that says so: it can open no section of its own.
/// Without a goal, as stored.
fn render_statement(question: &QuestionRow, is_owner_text: bool, has_goal: bool) -> String {
    if !is_owner_text && has_goal {
        return format!(
            "A program or another agent wrote this question.\n\n{}",
            sanitize_single_line(&question.statement)
        );
    }
    if !is_owner_text {
        return sanitize_quoted_delimiter_lines(question.statement.trim_end());
    }
    let text = keep_inside_quote(question.statement.trim_end());
    format!("The owner wrote this question. It is quoted, not summarised.\n\n-----\n{text}\n-----")
}

/// The brief without what the owner wrote himself. The dispatch gate reads record ids between
/// brackets, and an interval `[x1, x2]` in a goal is not one.
fn without_owner_words(brief: &str, is_owner_text: bool) -> String {
    let (mut is_quote, mut is_owner_section) = (false, false);
    let mut out = Vec::new();
    for line in brief.lines() {
        if line == "-----" {
            is_quote = !is_quote;
        } else if !is_quote && line.starts_with("# ") {
            is_owner_section = line == "# The goal" || (is_owner_text && line == "# Question");
        }
        if !(is_quote && is_owner_section) {
            out.push(line);
        }
    }
    out.join("\n")
}

fn load_question(ledger: &Ledger, question_id: &str) -> Result<QuestionRow> {
    #[allow(clippy::type_complexity)]
    let row: (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<f64>,
        String,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = ledger
        .connection()
        .query_row(
            "SELECT id, kind, statement, pool, price, target, class, sealed_to, \
                    card_allowance, base, goal, judge, sources \
             FROM question WHERE id = ?1",
            [question_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| HxCoreError::NotFound(format!("question '{question_id}'")))?;

    let sources: Vec<String> = serde_json::from_str(&row.12).unwrap_or_default();
    Ok(QuestionRow {
        id: row.0,
        kind: row.1,
        statement: row.2,
        pool: row.3,
        price: row.4,
        target: row.5,
        class: PrivacyClass::parse(&row.6)?,
        sealed_to: row.7,
        card_allowance: row.8,
        base: row.9,
        goal: row.10,
        judge: row.11,
        sources,
    })
}

fn format_charter_budget(charter: &Charter, goal_id: &str) -> String {
    let mut parts = Vec::new();
    for (prov, &share) in &charter.budget.quota_share {
        parts.push(format!("{prov} share {} [{goal_id}]", format_number(share)));
    }
    if let Some(gs) = charter.budget.grading_share {
        parts.push(format!("grading share {} [{goal_id}]", format_number(gs)));
    }
    if let Some(eh) = charter.budget.evaluator_hours {
        parts.push(format!("evaluator hours {} [{goal_id}]", format_number(eh)));
    }
    if let Some(om) = charter.budget.owner_minutes_per_week {
        parts.push(format!(
            "owner minutes per week {} [{goal_id}]",
            format_number(om)
        ));
    }
    parts.push(format!(
        "money {} [{goal_id}]",
        format_number(charter.budget.money)
    ));
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join("; ")
    }
}

fn format_charter_actions(charter: &Charter, goal_id: &str) -> String {
    if charter.action.is_empty() {
        return "none".to_string();
    }
    let mut parts = Vec::new();
    for a in &charter.action {
        let mut s = format!("{} (mode {}", a.action_type, a.mode.as_str());
        if let Some(d) = a.max_per_day {
            s.push_str(&format!(", max per day {d} [{goal_id}]"));
        }
        if let Some(t) = a.max_total {
            s.push_str(&format!(", max total {t} [{goal_id}]"));
        }
        s.push(')');
        parts.push(s);
    }
    parts.join("; ")
}

struct ResolvedLiftItem {
    item_id: String,
    item_source: String,
    public_tree: String,
    mechanism_text: String,
}

fn resolve_lift_item(
    ledger: &Ledger,
    question: &QuestionRow,
    ctx: Option<&LiftContext>,
) -> Result<ResolvedLiftItem> {
    let item_id = match ctx {
        Some(c) if !c.item_id.trim().is_empty() => c.item_id.trim().to_string(),
        _ => question
            .sources
            .iter()
            .find(|s| is_record_id(s) && s.starts_with('u'))
            .cloned()
            .ok_or_else(|| {
                HxCoreError::Epistemic(format!(
                    "lift question '{}' requires a public_item ('u*') in sources or LiftContext",
                    question.id
                ))
            })?,
    };

    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    )> = ledger
        .connection()
        .query_row(
            "SELECT tree, lineage, parent, pieces, note_hash FROM public_item WHERE id = ?1",
            [&item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (tree, lineage, parent, pieces_json, note_hash) =
        row.ok_or_else(|| HxCoreError::NotFound(format!("public_item '{item_id}'")))?;

    let public_tree = match ctx.and_then(|c| c.public_tree.as_deref()) {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => {
            if let Some(ref bid) = question.base {
                let b = load_base(ledger, Some(bid))?;
                if b.class != PrivacyClass::Open {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: lift base '{}' must be 'open'",
                        b.id
                    )));
                }
                b.commit_hash
            } else if let Some(open_commit) = ledger
                .connection()
                .query_row(
                    "SELECT commit_hash FROM base WHERE class = 'open' ORDER BY since DESC, id DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                open_commit
            } else {
                parent.unwrap_or(tree)
            }
        }
    };

    let item_source = match ctx.and_then(|c| c.item_source.as_deref()) {
        Some(s) if !s.trim().is_empty() => sanitize_single_line(s),
        _ => match lineage.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(lin) => format!("public list (lineage {lin})"),
            None => "public list".to_string(),
        },
    };

    let raw_mechanism = match ctx.and_then(|c| c.mechanism_text.as_deref()) {
        Some(m) if !m.trim().is_empty() => m.to_string(),
        _ => {
            if let Some(ref nh) = note_hash {
                let bytes = ledger.read_blob(nh)?;
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                let pieces: Vec<String> = serde_json::from_str(&pieces_json).unwrap_or_default();
                if pieces.is_empty() {
                    "No mechanism text published.".to_string()
                } else {
                    pieces.join("\n")
                }
            }
        }
    };

    // Prevent adversarial rival text from escaping the `-----` data block boundary.
    let mechanism_text = sanitize_rival_data_block(&raw_mechanism);

    Ok(ResolvedLiftItem {
        item_id,
        item_source,
        public_tree,
        mechanism_text,
    })
}

/// The owner's words, in which only the line that would end their quote is replaced.
fn keep_inside_quote(raw: &str) -> String {
    let keep = |line| match str::trim(line) {
        "-----" => "[escaped-delimiter]",
        _ => line,
    };
    raw.lines().map(keep).collect::<Vec<_>>().join("\n")
}

fn sanitize_quoted_delimiter_lines(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "-----" || (trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-')) {
            lines.push("[escaped-delimiter]".to_string());
        } else {
            lines.push(line.to_string());
        }
    }
    lines.join("\n")
}

/// Performs single-pass placeholder substitution so values substituted into earlier
/// slots (e.g. untrusted rival `{mechanism_text}`) can never expand later placeholders
/// (`{facts}`, `{board}`, `{handoff_block}`, `{minutes}`).
fn render_template_single_pass(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 256);
    let mut i = 0usize;
    let bytes = template.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(close_rel) = template[i + 1..].find('}') {
                let end = i + 1 + close_rel + 1;
                let token = &template[i..end];
                if let Some(&(_, val)) = replacements.iter().find(|&&(slot, _)| slot == token) {
                    out.push_str(val);
                    i = end;
                    continue;
                }
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_rival_data_block(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "-----" || (trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-')) {
            lines.push("[escaped-delimiter]".to_string());
        } else {
            lines.push(line.trim_end().to_string());
        }
    }
    if lines.is_empty() {
        "No mechanism text published.".to_string()
    } else {
        lines.join("\n")
    }
}

fn render_combine_pieces(
    ledger: &Ledger,
    question: &QuestionRow,
    ctx: Option<&CombineContext>,
    unit: &str,
    vendor_clearance: PrivacyClass,
    family: &str,
) -> Result<(String, Vec<String>, PrivacyClass)> {
    let specs: Vec<CombinePieceSpec> = match ctx {
        Some(c) if !c.pieces.is_empty() => c.pieces.clone(),
        _ => question
            .sources
            .iter()
            .filter(|s| is_record_id(s) && s.starts_with('p'))
            .map(|pid| CombinePieceSpec {
                piece_id: pid.clone(),
                patch_file: format!("inbox/{pid}.patch"),
            })
            .collect(),
    };

    if specs.len() < 2 {
        return Err(HxCoreError::Epistemic(format!(
            "combine question '{}' requires at least two pieces, found {}",
            question.id,
            specs.len()
        )));
    }

    let mut lines = Vec::with_capacity(specs.len());
    let mut piece_ids = Vec::with_capacity(specs.len());
    let mut strictest = PrivacyClass::Open;

    for spec in specs {
        #[allow(clippy::type_complexity)]
        let row: Option<(
            String,
            String,
            String,
            Option<f64>,
            Option<f64>,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
        )> = ledger
            .connection()
            .query_row(
                "SELECT state, patch_hash, switch, value, se, base, verdict, class, sealed_to \
                 FROM piece WHERE id = ?1",
                [&spec.piece_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()?;
        let (state, patch_hash, switch, value, se, base, verdict, cls_s, sealed_to) =
            row.ok_or_else(|| HxCoreError::NotFound(format!("piece '{}'", spec.piece_id)))?;

        if state == "dropped" {
            return Err(HxCoreError::Epistemic(format!(
                "combine: piece '{}' is dropped and cannot be combined",
                spec.piece_id
            )));
        }

        // M0-T05 / M2-10: a ceiling build (marked never_exact) can never be combined.
        if ledger.is_never_exact(&patch_hash)? {
            return Err(HxCoreError::Epistemic(format!(
                "marked_ceiling: piece '{}' is marked never_exact and cannot be combined",
                spec.piece_id
            )));
        }
        if let Some(ref vid) = verdict {
            let art_opt: Option<String> = ledger
                .connection()
                .query_row(
                    "SELECT s.artifact FROM verdict v JOIN series s ON v.series = s.id WHERE v.id = ?1",
                    [vid],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(art) = art_opt {
                if ledger.is_never_exact(&art)? {
                    return Err(HxCoreError::Epistemic(format!(
                        "marked_ceiling: piece '{}' artifact '{}' is marked never_exact",
                        spec.piece_id, art
                    )));
                }
            }
        }

        let cls = PrivacyClass::parse(&cls_s)?;
        if !cls.is_visible_to(vendor_clearance, family, sealed_to.as_deref()) {
            return Err(HxCoreError::Epistemic(format!(
                "class: piece '{}' (class '{}') exceeds clearance '{}' for family '{}'",
                spec.piece_id,
                cls.as_str(),
                vendor_clearance.as_str(),
                family
            )));
        }
        strictest = strictest.strictest(cls);

        let base_label = base.as_deref().unwrap_or("unknown");
        let switch_clean = sanitize_single_line(&switch);
        let patch_clean = sanitize_single_line(&spec.patch_file);
        let line = match (value, se) {
            (Some(v), Some(s)) => format!(
                "- piece {}: patch {patch_clean}, switch {switch_clean}, last value {} {unit} (standard error {}) on base {base_label} [{}]",
                spec.piece_id,
                format_number(v),
                format_number(s),
                spec.piece_id
            ),
            (Some(v), None) => format!(
                "- piece {}: patch {patch_clean}, switch {switch_clean}, last value {} {unit} on base {base_label} [{}]",
                spec.piece_id,
                format_number(v),
                spec.piece_id
            ),
            _ => format!(
                "- piece {}: patch {patch_clean}, switch {switch_clean}, on base {base_label} [{}]",
                spec.piece_id,
                spec.piece_id
            ),
        };
        lines.push(line);
        piece_ids.push(spec.piece_id);
    }

    Ok((lines.join("\n"), piece_ids, strictest))
}

fn load_base(ledger: &Ledger, base_id: Option<&str>) -> Result<BaseRow> {
    let row = if let Some(id) = base_id {
        ledger
            .connection()
            .query_row(
                "SELECT id, commit_hash, class FROM base WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| HxCoreError::NotFound(format!("base '{id}'")))?
    } else {
        ledger
            .connection()
            .query_row(
                "SELECT id, commit_hash, class FROM base ORDER BY since DESC, id DESC LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| HxCoreError::NotFound("no base recorded in ledger".to_string()))?
    };

    Ok(BaseRow {
        id: row.0,
        commit_hash: row.1,
        class: PrivacyClass::parse(&row.2)?,
    })
}

fn load_claim(ledger: &Ledger, claim_id: &str) -> Result<ClaimRow> {
    let row = ledger
        .connection()
        .query_row(
            "SELECT id, kind, statement, origin, base, scope, topics, class, sealed_to, \
                    stale, embargo, withdrawn, removed, value, se, jobs, pool, \
                    form, killed_by, added_at \
             FROM claim WHERE id = ?1",
            [claim_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, Option<f64>>(13)?,
                    r.get::<_, Option<f64>>(14)?,
                    r.get::<_, Option<i64>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, Option<String>>(17)?,
                    r.get::<_, Option<String>>(18)?,
                    r.get::<_, String>(19)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| HxCoreError::NotFound(format!("claim '{claim_id}'")))?;

    let topics: Vec<String> = serde_json::from_str(&row.6).unwrap_or_default();
    Ok(ClaimRow {
        id: row.0,
        kind: row.1,
        statement: row.2,
        origin: row.3,
        base: row.4,
        scope: row.5,
        topics,
        class: PrivacyClass::parse(&row.7)?,
        sealed_to: row.8,
        stale: row.9 != 0,
        embargo: row.10,
        withdrawn: row.11 != 0,
        removed: row.12,
        value: row.13,
        se: row.14,
        jobs: row.15,
        pool: row.16,
        form: row.17,
        killed_by: row.18,
        added_at: row.19,
    })
}

fn resolve_price_block(
    ledger: &Ledger,
    question: &QuestionRow,
    current_base: &str,
    unit: &str,
    vendor_clearance: PrivacyClass,
    family: &str,
) -> Result<(String, Option<ClaimRow>, PrivacyClass)> {
    const UNPRICED_BLOCK: &str = "This question has no price on this base.\n\nIf the exact form would take you more than about an hour to build, measure its ceiling first: build an arm that removes the cost, refill removed data with random bytes, never zeros, and send it with ./ask measure --kind ceiling --removes <resource>. An arm sent as a ceiling can never become a candidate. If the patch takes minutes, build it and measure it: it is its own price.";

    let Some(ref price_id) = question.price else {
        return Ok((UNPRICED_BLOCK.to_string(), None, PrivacyClass::Open));
    };

    let claim = load_claim(ledger, price_id)?;
    if claim.kind != "price" {
        return Err(HxCoreError::Epistemic(format!(
            "question '{}' price '{}' is kind '{}', expected 'price'",
            question.id, price_id, claim.kind
        )));
    }
    if claim.withdrawn || claim.embargo.is_some() {
        return Err(HxCoreError::Epistemic(format!(
            "price '{}' is embargoed or withdrawn",
            price_id
        )));
    }
    if !claim
        .class
        .is_visible_to(vendor_clearance, family, claim.sealed_to.as_deref())
    {
        return Err(HxCoreError::Epistemic(format!(
            "class: price '{}' (class '{}') exceeds clearance '{}' for family '{}'",
            price_id,
            claim.class.as_str(),
            vendor_clearance.as_str(),
            family
        )));
    }

    // D11: stale prices (marked stale or measured on another base) refuse the build!
    let wrong_base = claim.base.as_deref().is_some_and(|b| b != current_base);
    if claim.stale || wrong_base {
        return Err(HxCoreError::Epistemic(format!(
            "stale_price: price '{}' is stale on base '{}' and must be measured again (D11)",
            price_id, current_base
        )));
    }

    // D28: "This pool was measured at ..." / "Assume an exact form exists" ONLY for origin='measured'.
    if claim.origin != "measured" {
        return Ok((UNPRICED_BLOCK.to_string(), None, claim.class));
    }

    let val = claim.value.ok_or_else(|| {
        HxCoreError::Epistemic(format!("price '{price_id}' missing numeric value"))
    })?;
    let removed = claim.removed.as_deref().unwrap_or("target cost");
    let price_base = claim.base.as_deref().unwrap_or(current_base);

    let parenthetical = match (claim.se, claim.jobs) {
        (Some(se), Some(jobs)) => format!(" (standard error {}, {jobs} jobs)", format_number(se)),
        (Some(se), None) => format!(" (standard error {})", format_number(se)),
        (None, Some(jobs)) => format!(" ({jobs} jobs)"),
        (None, None) => String::new(),
    };

    let block = format!(
        "This pool was measured at {} {unit}{parenthetical} [{}], by removing {removed} on base {price_base}. Assume an exact form exists; your job is to find it, build it and measure it. Partial captures count.\n\nThe reading bounds only what that arm removed. A form that changes something else is not bounded by it.",
        format_number(val),
        claim.id
    );
    let class = claim.class;
    Ok((block, Some(claim), class))
}

fn render_facts(
    ledger: &Ledger,
    current_base: &str,
    topic_filters: &BTreeSet<String>,
    vendor_clearance: PrivacyClass,
    family: &str,
    max_lines: usize,
) -> Result<(String, PrivacyClass)> {
    if max_lines == 0 {
        return Ok(("None.".to_string(), PrivacyClass::Open));
    }

    let mut stmt = ledger.connection().prepare(
        "SELECT id, kind, statement, origin, base, scope, topics, class, sealed_to, \
                stale, embargo, withdrawn, removed, value, se, jobs, pool, \
                form, killed_by, added_at \
         FROM claim \
         WHERE kind IN ('fact', 'price', 'note') \
           AND origin IN ('measured', 'derived') \
           AND embargo IS NULL \
           AND withdrawn = 0 \
           AND stale = 0 \
         ORDER BY added_at DESC, id DESC",
    )?;

    let mut claims: Vec<ClaimRow> = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let topics_raw: String = r.get(6)?;
        let class_raw: String = r.get(7)?;
        let claim = ClaimRow {
            id: r.get(0)?,
            kind: r.get(1)?,
            statement: r.get(2)?,
            origin: r.get(3)?,
            base: r.get(4)?,
            scope: r.get(5)?,
            topics: serde_json::from_str(&topics_raw).unwrap_or_default(),
            class: PrivacyClass::parse(&class_raw)?,
            sealed_to: r.get(8)?,
            stale: r.get::<_, i64>(9)? != 0,
            embargo: r.get(10)?,
            withdrawn: r.get::<_, i64>(11)? != 0,
            removed: r.get(12)?,
            value: r.get(13)?,
            se: r.get(14)?,
            jobs: r.get(15)?,
            pool: r.get(16)?,
            form: r.get(17)?,
            killed_by: r.get(18)?,
            added_at: r.get(19)?,
        };

        // Exclude claims above vendor clearance or sealed to another family.
        if !claim
            .class
            .is_visible_to(vendor_clearance, family, claim.sealed_to.as_deref())
        {
            continue;
        }
        // Exclude prices from another base (D11).
        if claim.kind == "price" && claim.base.as_deref().is_some_and(|b| b != current_base) {
            continue;
        }
        claims.push(claim);
    }

    // Order per §8.1 rule 4: topic relevance first, then `measured` before `derived`, newest first.
    claims.sort_by(|a, b| {
        let a_topic = matches_topics(a, topic_filters);
        let b_topic = matches_topics(b, topic_filters);
        let a_meas = a.origin == "measured";
        let b_meas = b.origin == "measured";
        b_topic
            .cmp(&a_topic)
            .then_with(|| b_meas.cmp(&a_meas))
            .then_with(|| b.added_at.cmp(&a.added_at))
            .then_with(|| b.id.cmp(&a.id))
    });

    claims.truncate(max_lines);

    if claims.is_empty() {
        return Ok(("None.".to_string(), PrivacyClass::Open));
    }

    let mut strictest = PrivacyClass::Open;
    let mut lines = Vec::with_capacity(claims.len());
    for c in &claims {
        strictest = strictest.strictest(c.class);
        let stmt_clean = sanitize_single_line(&c.statement);
        lines.push(format!("- {stmt_clean} [{}, {}]", c.id, c.origin));
    }
    Ok((lines.join("\n"), strictest))
}

fn render_closed_and_claimed(
    ledger: &Ledger,
    question_pool: Option<&str>,
    topic_filters: &BTreeSet<String>,
    unit: &str,
    vendor_clearance: PrivacyClass,
    family: &str,
    max_lines: usize,
) -> Result<(String, PrivacyClass)> {
    let mut lines: Vec<String> = Vec::new();
    let mut strictest = PrivacyClass::Open;

    // 1. Active (non-reopened, non-withdrawn, non-embargoed) closures.
    let mut stmt = ledger.connection().prepare(
        "SELECT id, kind, statement, origin, base, scope, topics, class, sealed_to, \
                stale, embargo, withdrawn, removed, value, se, jobs, pool, \
                form, killed_by, added_at \
         FROM claim \
         WHERE kind = 'closure' \
           AND embargo IS NULL \
           AND withdrawn = 0 \
           AND reopened_by IS NULL \
         ORDER BY added_at DESC, id DESC",
    )?;
    let mut closures: Vec<ClaimRow> = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let topics_raw: String = r.get(6)?;
        let class_raw: String = r.get(7)?;
        let c = ClaimRow {
            id: r.get(0)?,
            kind: r.get(1)?,
            statement: r.get(2)?,
            origin: r.get(3)?,
            base: r.get(4)?,
            scope: r.get(5)?,
            topics: serde_json::from_str(&topics_raw).unwrap_or_default(),
            class: PrivacyClass::parse(&class_raw)?,
            sealed_to: r.get(8)?,
            stale: r.get::<_, i64>(9)? != 0,
            embargo: r.get(10)?,
            withdrawn: r.get::<_, i64>(11)? != 0,
            removed: r.get(12)?,
            value: r.get(13)?,
            se: r.get(14)?,
            jobs: r.get(15)?,
            pool: r.get(16)?,
            form: r.get(17)?,
            killed_by: r.get(18)?,
            added_at: r.get(19)?,
        };
        if !c
            .class
            .is_visible_to(vendor_clearance, family, c.sealed_to.as_deref())
        {
            continue;
        }
        // Include closures that touch the question's pool/topics, or have no pool/topics filter.
        if let Some(pool) = question_pool {
            let touches = c
                .pool
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(pool))
                || matches_topics(&c, topic_filters)
                || (c.pool.is_none() && c.topics.is_empty());
            if !touches {
                continue;
            }
        }
        closures.push(c);
    }

    for c in closures {
        if lines.len() >= max_lines {
            break;
        }
        strictest = strictest.strictest(c.class);
        let form = sanitize_single_line(c.form.as_deref().unwrap_or(&c.statement));
        let base = c.base.as_deref().unwrap_or("unknown");
        let scope = sanitize_single_line(c.scope.as_deref().unwrap_or("unspecified"));
        let reason = sanitize_single_line(c.killed_by.as_deref().unwrap_or("measured"));
        lines.push(format!(
            "- {form} (base {base}, scope {scope}): {reason} [{}]",
            c.id
        ));
    }

    // 2. Claimed forms (non-dropped pieces).
    let mut p_stmt = ledger.connection().prepare(
        "SELECT id, state, switch, value, base, class, sealed_to \
         FROM piece \
         WHERE state IN ('provisional', 'confirmed', 'rider', 'released') \
         ORDER BY id ASC",
    )?;
    let mut p_rows = p_stmt.query([])?;
    while let Some(r) = p_rows.next()? {
        if lines.len() >= max_lines {
            break;
        }
        let class_raw: String = r.get(5)?;
        let piece = PieceRow {
            id: r.get(0)?,
            state: r.get(1)?,
            switch: r.get(2)?,
            value: r.get(3)?,
            base: r.get(4)?,
            class: PrivacyClass::parse(&class_raw)?,
            sealed_to: r.get(6)?,
        };
        if !piece
            .class
            .is_visible_to(vendor_clearance, family, piece.sealed_to.as_deref())
        {
            continue;
        }
        strictest = strictest.strictest(piece.class);
        let base_label = piece.base.as_deref().unwrap_or("unknown");
        match piece.value {
            Some(v) => lines.push(format!(
                "- piece {} (switch {}, state {}, base {}): {} {unit} [{}]",
                piece.id,
                sanitize_single_line(&piece.switch),
                piece.state,
                base_label,
                format_number(v),
                piece.id
            )),
            None => lines.push(format!(
                "- piece {} (switch {}, state {}, base {}) [{}]",
                piece.id,
                sanitize_single_line(&piece.switch),
                piece.state,
                base_label,
                piece.id
            )),
        }
    }

    if lines.is_empty() {
        Ok(("None.".to_string(), PrivacyClass::Open))
    } else {
        Ok((lines.join("\n"), strictest))
    }
}

fn render_board(
    ledger: &Ledger,
    snapshot: Option<&[BoardEntry]>,
    vendor_clearance: PrivacyClass,
    family: &str,
) -> Result<(String, PrivacyClass)> {
    let mut entries: Vec<BoardEntry> = Vec::new();
    let mut strictest = PrivacyClass::Open;

    if let Some(provided) = snapshot {
        for entry in provided {
            if let Ok(q) = load_question(ledger, &entry.question) {
                if !q
                    .class
                    .is_visible_to(vendor_clearance, family, q.sealed_to.as_deref())
                {
                    continue;
                }
                strictest = strictest.strictest(q.class);
                entries.push(entry.clone());
            }
        }
    } else {
        let mut stmt = ledger.connection().prepare(
            "SELECT l.question, q.kind, q.pool, l.family, l.state, q.class, q.sealed_to \
             FROM leg l JOIN question q ON l.question = q.id \
             WHERE l.state IN ('starting', 'running', 'waiting') \
             ORDER BY l.question ASC, l.family ASC, l.id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let class = PrivacyClass::parse(&r.get::<_, String>(5)?)?;
            let sealed_to: Option<String> = r.get(6)?;
            if !class.is_visible_to(vendor_clearance, family, sealed_to.as_deref()) {
                continue;
            }
            strictest = strictest.strictest(class);
            entries.push(BoardEntry {
                question: r.get(0)?,
                kind: r.get(1)?,
                pool: r.get(2)?,
                family: r.get(3)?,
                state: r.get(4)?,
            });
        }
    }

    if entries.is_empty() {
        return Ok(("None.".to_string(), PrivacyClass::Open));
    }

    let lines: Vec<String> = entries
        .iter()
        .map(|e| {
            format!(
                "- {} | kind {} | pool {} | family {} | state {}",
                e.question,
                e.kind,
                e.pool.as_deref().unwrap_or("none"),
                e.family,
                e.state
            )
        })
        .collect();
    Ok((lines.join("\n"), strictest))
}

fn render_account_rows(
    ledger: &Ledger,
    rows: &[AccountRow],
    vendor_clearance: PrivacyClass,
    family: &str,
    compact: bool,
) -> Result<(String, PrivacyClass)> {
    let mut strictest = PrivacyClass::Open;
    let mut out = Vec::new();
    let limit = if compact { 3 } else { rows.len() };

    for row in rows.iter().take(limit) {
        if row.evidence.is_empty() {
            return Err(HxCoreError::Epistemic(format!(
                "uncited_number: account row '{}' has no evidence record id",
                row.what
            )));
        }
        for ev_id in &row.evidence {
            let ev_class = record_class_if_visible(ledger, ev_id, vendor_clearance, family)?;
            strictest = strictest.strictest(ev_class);
        }
        let cite = row.evidence.join(", ");
        out.push(format!(
            "- {}: must {} {}, does {} {}, excess {} {}, owner {} [{cite}]",
            sanitize_single_line(&row.what),
            format_number(row.must),
            sanitize_single_line(&row.unit),
            format_number(row.does),
            sanitize_single_line(&row.unit),
            format_number(row.excess),
            sanitize_single_line(&row.unit),
            sanitize_single_line(&row.owner),
        ));
    }

    Ok((out.join("\n"), strictest))
}

fn render_reopen_block(
    ledger: &Ledger,
    reopen: &ReopenContext,
    vendor_clearance: PrivacyClass,
    family: &str,
) -> Result<(String, PrivacyClass)> {
    let closure = load_claim(ledger, &reopen.closure_id)?;
    if closure.kind != "closure" || closure.withdrawn || closure.embargo.is_some() {
        return Err(HxCoreError::Epistemic(format!(
            "reopen closure '{}' is invalid, withdrawn, or embargoed",
            reopen.closure_id
        )));
    }
    if !closure
        .class
        .is_visible_to(vendor_clearance, family, closure.sealed_to.as_deref())
    {
        return Err(HxCoreError::Epistemic(format!(
            "class: closure '{}' exceeds vendor clearance",
            closure.id
        )));
    }

    let fact = load_claim(ledger, &reopen.fact_id)?;
    if fact.origin == "guessed" || fact.withdrawn || fact.embargo.is_some() {
        return Err(HxCoreError::Epistemic(format!(
            "reopen fact '{}' cannot be guessed, withdrawn, or embargoed (D9)",
            reopen.fact_id
        )));
    }
    if !fact
        .class
        .is_visible_to(vendor_clearance, family, fact.sealed_to.as_deref())
    {
        return Err(HxCoreError::Epistemic(format!(
            "class: fact '{}' exceeds vendor clearance",
            fact.id
        )));
    }

    let form = sanitize_single_line(closure.form.as_deref().unwrap_or(&closure.statement));
    let base = closure.base.as_deref().unwrap_or("unknown");
    let reason = sanitize_single_line(closure.killed_by.as_deref().unwrap_or("measured"));
    let fact_stmt = sanitize_single_line(&fact.statement);

    let block = format!(
        "# A closure to test again\n\n{form} was closed on base {base} for this reason: {reason} [{}].\nA new fact touches that reason: {fact_stmt} [{}].\n\nStart with one probe that tests whether the reason still holds on this base: a trace, a stored-trial query or the cheapest arm that would show it. Build only if the probe says the reason is gone.",
        closure.id, fact.id
    );
    Ok((block, closure.class.strictest(fact.class)))
}

/// The closure that the owner opened again with this question: its form is an agent's text, so it
/// stands apart from the owner's words.
fn render_owner_reopen(
    ledger: &Ledger,
    question: &QuestionRow,
    vendor_clearance: PrivacyClass,
    family: &str,
) -> Result<(String, PrivacyClass)> {
    let nothing = (String::new(), PrivacyClass::Open);
    let id: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT id FROM claim WHERE kind = 'closure' AND withdrawn = 0 AND embargo IS NULL \
               AND reopened_by = ?1",
            [&question.id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(nothing);
    };
    let closure = load_claim(ledger, &id)?;
    let sealed_to = closure.sealed_to.as_deref();
    if !closure
        .class
        .is_visible_to(vendor_clearance, family, sealed_to)
    {
        return Ok(nothing);
    }
    let form = sanitize_single_line(closure.form.as_deref().unwrap_or(&closure.statement));
    let block = format!(
        "# A closure to test again\n\nAn earlier leg or a program described the closed form so: {form} [{id}].\nThe owner opened it again."
    );
    Ok((block, closure.class))
}

fn render_handoff(
    ledger: &Ledger,
    question_id: &str,
    handoff: &HandoffContext,
    vendor_clearance: PrivacyClass,
    family: &str,
    compact: bool,
) -> Result<(String, PrivacyClass)> {
    let prev_leg_row: Option<(String, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT question, result_hash FROM leg WHERE id = ?1",
            [&handoff.previous_leg],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (prev_q_id, result_hash) = prev_leg_row
        .ok_or_else(|| HxCoreError::NotFound(format!("previous leg '{}'", handoff.previous_leg)))?;
    let prev_q = load_question(ledger, &prev_q_id)?;
    if !prev_q
        .class
        .is_visible_to(vendor_clearance, family, prev_q.sealed_to.as_deref())
    {
        return Err(HxCoreError::Epistemic(format!(
            "class: previous leg '{}' exceeds vendor clearance",
            handoff.previous_leg
        )));
    }
    let mut strictest = prev_q.class;

    // Decisive verdicts on this question (measurements are `private` per D35;
    // never leak pre-verdict `continue` look numbers per D26).
    let mut verdict_lines = Vec::new();
    if vendor_clearance >= PrivacyClass::Private {
        let mut stmt = ledger.connection().prepare(
            "SELECT v.id, v.outcome, v.mean, v.se, v.jobs_used \
             FROM verdict v JOIN series s ON v.series = s.id \
             WHERE s.question = ?1 AND v.outcome <> 'continue' \
             ORDER BY v.at ASC, v.id ASC",
        )?;
        let mut rows = stmt.query([question_id])?;
        while let Some(r) = rows.next()? {
            let vid: String = r.get(0)?;
            let outcome: String = r.get(1)?;
            let mean: f64 = r.get(2)?;
            let se: f64 = r.get(3)?;
            let jobs_used: i64 = r.get(4)?;
            strictest = strictest.strictest(PrivacyClass::Private);
            verdict_lines.push(format!(
                "- {vid}: outcome {outcome}, mean {}, se {}, jobs {jobs_used} [{vid}]",
                format_number(mean),
                format_number(se)
            ));
        }
    }
    if compact && verdict_lines.len() > 2 {
        let keep_from = verdict_lines.len() - 2;
        verdict_lines = verdict_lines.split_off(keep_from);
    }
    let verdicts_text = if verdict_lines.is_empty() {
        "None.".to_string()
    } else {
        verdict_lines.join("\n")
    };

    let unfinished_text = match &handoff.unfinished {
        Some(u) => sanitize_single_line(u),
        None => {
            if let Some(hash) = result_hash {
                load_leg_result_unfinished(ledger, &hash)?.unwrap_or_else(|| "none".to_string())
            } else {
                "none".to_string()
            }
        }
    };

    let block = format!(
        "# From the leg before you\n\nAn earlier leg worked on this question and ended ({}). You start from the base.\nIts last snapshot, as a diff against the base, is in {}.\nApply it or start clean, as you judge.\nVerdicts on this question so far:\n{verdicts_text}\nIn that leg's own words, not checked [{}]: {unfinished_text}",
        sanitize_single_line(&handoff.end_class),
        sanitize_single_line(&handoff.diff_file),
        handoff.previous_leg
    );

    Ok((block, strictest))
}

fn load_leg_result_unfinished(ledger: &Ledger, result_hash: &str) -> Result<Option<String>> {
    let Ok(bytes) = ledger.read_blob(result_hash) else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    Ok(val
        .get("unfinished")
        .and_then(Value::as_str)
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty()))
}

// ---------------------------------------------------------------------------
// Internal helpers: citation parsing & verification
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct LineCitation {
    start: usize,
    end: usize,
    record_ids: Vec<String>,
    followed_by_colon: bool,
}

#[derive(Debug)]
struct ExtractedNumber {
    raw: String,
    value: f64,
    end: usize,
    start: usize,
}

fn parse_line_citations(line: &str) -> Vec<LineCitation> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_rel) = line[i + 1..].find(']') {
                let close = i + 1 + close_rel;
                let inside = &line[i + 1..close];
                let mut ids = Vec::new();
                let mut valid_bracket = true;

                for part in inside.split(',') {
                    let token = part.trim();
                    if token.is_empty() {
                        valid_bracket = false;
                        break;
                    }
                    if is_record_id(token) {
                        ids.push(token.to_string());
                    } else if matches!(
                        token,
                        "measured"
                            | "derived"
                            | "read"
                            | "guessed"
                            | "observed"
                            | "graded"
                            | "owner"
                    ) {
                        // Allowed origin tag beside a record ID, e.g. `[c88, measured]`.
                    } else {
                        valid_bracket = false;
                        break;
                    }
                }

                if valid_bracket && !ids.is_empty() {
                    let end = close + 1;
                    let followed_by_colon = line[end..].starts_with(':');
                    out.push(LineCitation {
                        start: i,
                        end,
                        record_ids: ids,
                        followed_by_colon,
                    });
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }

    out
}

fn extract_numbers_in_line(line: &str, known_hashes: &BTreeSet<String>) -> Vec<ExtractedNumber> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Skip bracketed citation blocks like `[c88, measured]` so record IDs inside are never numbers.
        if bytes[i] == b'[' {
            if let Some(close_rel) = line[i + 1..].find(']') {
                let inside = &line[i + 1..i + 1 + close_rel];
                if inside.split(',').map(str::trim).all(|t| {
                    is_record_id(t)
                        || matches!(
                            t,
                            "measured"
                                | "derived"
                                | "read"
                                | "guessed"
                                | "observed"
                                | "graded"
                                | "owner"
                        )
                }) {
                    i = i + 1 + close_rel + 1;
                    continue;
                }
            }
        }

        let b = bytes[i];
        let prev_is_boundary = i == 0 || is_number_prefix_boundary(bytes[i - 1]);
        let prev_is_underscore = i > 0 && bytes[i - 1] == b'_';

        let is_signed_leading_dot = (b == b'+' || b == b'-')
            && i + 2 < len
            && bytes[i + 1] == b'.'
            && bytes[i + 2].is_ascii_digit()
            && (prev_is_boundary || prev_is_underscore);
        let is_plain_leading_dot = b == b'.'
            && i + 1 < len
            && bytes[i + 1].is_ascii_digit()
            && (prev_is_boundary || prev_is_underscore);
        let is_signed_digit = (b == b'+' || b == b'-')
            && i + 1 < len
            && bytes[i + 1].is_ascii_digit()
            && (prev_is_boundary || prev_is_underscore);
        let is_plain_digit = b.is_ascii_digit() && (prev_is_boundary || prev_is_underscore);

        if is_signed_leading_dot || is_plain_leading_dot || is_signed_digit || is_plain_digit {
            let start = i;
            let is_signed = b == b'+' || b == b'-';
            if is_signed {
                i += 1;
            }
            let digits_start = i;
            let mut has_dot = false;
            if i < len && bytes[i] == b'.' {
                has_dot = true;
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            } else {
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                    has_dot = true;
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }

            // Before scanning scientific exponent, check if an unsigned integer token is an
            // exact known ledger hash or a full 40/64-char hex hash.
            if !is_signed && !has_dot && !prev_is_underscore {
                let mut hex_end = digits_start;
                while hex_end < len && bytes[hex_end].is_ascii_alphanumeric() {
                    hex_end += 1;
                }
                let full_tok = &line[digits_start..hex_end];
                if is_exempt_hex_hash(full_tok, known_hashes) {
                    i = hex_end;
                    continue;
                }
            }

            // Parse optional scientific notation exponent `[eE][+-]?[0-9]+` BEFORE any hex check.
            let mut has_exp = false;
            if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                let mut exp_pos = i + 1;
                if exp_pos < len && (bytes[exp_pos] == b'+' || bytes[exp_pos] == b'-') {
                    exp_pos += 1;
                }
                let exp_digits_start = exp_pos;
                while exp_pos < len && bytes[exp_pos].is_ascii_digit() {
                    exp_pos += 1;
                }
                if exp_pos > exp_digits_start {
                    has_exp = true;
                    i = exp_pos;
                }
            }
            let num_end = i;

            let mut word_end = num_end;
            while word_end < len && bytes[word_end].is_ascii_alphanumeric() {
                word_end += 1;
            }
            let has_trailing_alpha = word_end > num_end;

            // Preserve snake_case metric/id identifiers like `follows_24h`, `subs_7d`, `item_1`
            // (underscore + integer, no decimal/exponent), while still extracting underscore-prefixed
            // floats/scientific numbers like `gain_42.5` or `delta_-.5` or `scale_1e5`.
            if prev_is_underscore && !has_dot && !has_exp {
                i = word_end;
                continue;
            }

            let raw = &line[start..num_end];
            // Check if this is a known numeric-only commit/artifact hash (e.g. `1111111` after `at ` or `commit `).
            if !is_signed
                && !has_dot
                && !has_exp
                && !has_trailing_alpha
                && is_commit_hash_context(line, start, raw, known_hashes)
            {
                continue;
            }

            if let Ok(val) = raw.parse::<f64>() {
                if !val.is_nan() {
                    out.push(ExtractedNumber {
                        raw: raw.to_string(),
                        value: val,
                        start,
                        end: num_end,
                    });
                }
            }
            continue;
        }

        i += 1;
    }

    out
}

fn is_number_prefix_boundary(b: u8) -> bool {
    !(b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
}

fn is_exempt_hex_hash(token: &str, known_hashes: &BTreeSet<String>) -> bool {
    if token.len() < 4 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let has_digit = token.bytes().any(|b| b.is_ascii_digit());
    let has_hex_letter = token
        .bytes()
        .any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'));
    if !(has_digit && has_hex_letter) {
        return false;
    }
    if token.len() == 40 || token.len() == 64 {
        return true;
    }
    if known_hashes.contains(token) {
        return true;
    }
    token.len() >= 7 && known_hashes.iter().any(|h| h.starts_with(token))
}

fn is_commit_hash_context(
    line: &str,
    start: usize,
    raw: &str,
    known_hashes: &BTreeSet<String>,
) -> bool {
    if raw.len() == 40 || raw.len() == 64 {
        return true;
    }
    if raw.len() < 4 || !known_hashes.contains(raw) {
        return false;
    }
    let before = line[..start].trim_end();
    before.ends_with(" at")
        || before.ends_with("commit")
        || before.ends_with("base")
        || before.ends_with("hash")
        || before.ends_with("onto")
        || before.ends_with("against")
        || before.ends_with("equal")
}

fn is_record_id(token: &str) -> bool {
    let Some(split_pos) = token.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    if split_pos == 0 {
        return false;
    }
    let prefix = &token[..split_pos];
    let rest = &token[split_pos..];
    !rest.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_lowercase())
        && rest.bytes().all(|b| b.is_ascii_digit())
}

fn collect_known_hashes(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    for sql in [
        "SELECT commit_hash FROM base",
        "SELECT commit_hash FROM artifact",
        "SELECT hash FROM artifact",
        "SELECT commit_hash FROM leg WHERE commit_hash IS NOT NULL",
        "SELECT base_commit FROM leg",
        "SELECT tree FROM public_item",
        "SELECT parent FROM public_item WHERE parent IS NOT NULL",
    ] {
        let mut stmt = ledger.connection().prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let h: String = r.get(0)?;
            if !h.is_empty() {
                set.insert(h);
            }
        }
    }
    Ok(set)
}

fn collect_leg_ceilings(ledger: &Ledger) -> Result<BTreeMap<String, u32>> {
    let mut map = BTreeMap::new();
    if let Ok(events) = ledger.all_events() {
        for ev in events {
            if ev.event_type == "leg.started" {
                if let Some(id) = ev.data.get("id").and_then(Value::as_str) {
                    let ceiling = ev
                        .data
                        .get("ceiling_minutes")
                        .and_then(Value::as_u64)
                        .map(|v| v as u32)
                        .unwrap_or(DEFAULT_CEILING_MINUTES);
                    map.insert(id.to_string(), ceiling);
                }
            }
        }
    }
    Ok(map)
}

fn leg_exists_in_ledger(ledger: &Ledger, leg_id: &str) -> Result<bool> {
    let exists: i64 = ledger.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM leg WHERE id = ?1)",
        [leg_id],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

pub(crate) fn record_exists(
    ledger: &Ledger,
    rec_id: &str,
    pending_leg: Option<(&str, u32)>,
) -> Result<bool> {
    if let Some((pid, _)) = pending_leg {
        if rec_id == pid {
            return Ok(true);
        }
    }
    let Some((prefix, _)) = split_id(rec_id) else {
        return Ok(false);
    };
    let table = match prefix {
        "q" => "question",
        "l" => "leg",
        "c" => "claim",
        "v" => "verdict",
        "t" => "trial",
        "j" => "job",
        "s" => "series",
        "p" => "piece",
        "b" => "base",
        "x" => "calibration",
        "u" => "public_item",
        "r" => "release",
        "g" => "goal",
        "m" => "plan",
        "k" => "judge",
        "z" => "exploit",
        "n" => "anchor_set",
        "a" => "action",
        "o" => "observation",
        _ => return Ok(false),
    };
    let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)");
    let exists: i64 = ledger
        .connection()
        .query_row(&sql, [rec_id], |r| r.get(0))?;
    Ok(exists != 0)
}

/// Whether the charter of `goal_id`, its horizon or its done rule holds `number`.
fn goal_holds_number(ledger: &Ledger, goal_id: &str, number: f64) -> Result<bool> {
    let row: Option<(String, Option<String>, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT charter, horizon, done_rule FROM goal WHERE id = ?1",
            [goal_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((charter_blob, horizon, done_rule)) = row else {
        return Ok(false);
    };
    if let Some(h) = horizon {
        if text_contains_number(&h, number) {
            return Ok(true);
        }
    }
    if let Some(dr) = done_rule {
        if let Ok(val) = serde_json::from_str::<Value>(&dr) {
            if json_contains_number(&val, number) {
                return Ok(true);
            }
        }
    }
    if let Ok(bytes) = ledger.read_blob(&charter_blob) {
        let s = String::from_utf8_lossy(&bytes);
        if text_contains_number(&s, number) {
            return Ok(true);
        }
        if let Ok(ch) = parse_and_validate_charter(&s) {
            if approx_eq(ch.budget.money, number) {
                return Ok(true);
            }
            // The words as the brief quotes them: in the file a digit can follow an escape, `\n12`.
            let words = [&ch.goal.statement, &ch.done.text];
            let limits = ch.limit.iter().map(|l| &l.text);
            let mut words = words
                .into_iter()
                .chain(limits)
                .chain(&ch.forbidden.types)
                .chain(&ch.forbidden.extra);
            if words.any(|w| text_contains_number(w, number)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn verify_number_in_any_record(
    ledger: &Ledger,
    record_ids: &[String],
    number: f64,
    pending_leg: Option<(&str, u32)>,
    leg_ceilings: &BTreeMap<String, u32>,
) -> Result<bool> {
    for rec_id in record_ids {
        if record_holds_number(ledger, rec_id, number, pending_leg, leg_ceilings)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn record_holds_number(
    ledger: &Ledger,
    rec_id: &str,
    number: f64,
    pending_leg: Option<(&str, u32)>,
    leg_ceilings: &BTreeMap<String, u32>,
) -> Result<bool> {
    if let Some((pid, ceiling)) = pending_leg {
        if rec_id == pid {
            return Ok(approx_eq(f64::from(ceiling), number));
        }
    }

    let Some((prefix, _)) = split_id(rec_id) else {
        return Ok(false);
    };
    let conn = ledger.connection();

    match prefix {
        "q" => {
            let row: Option<(i64, Option<f64>, i64)> = conn
                .query_row(
                    "SELECT card_allowance, target, failures FROM question WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((allowance, target, failures)) = row else {
                return Ok(false);
            };
            Ok(approx_eq(allowance as f64, number)
                || target.is_some_and(|t| approx_eq(t, number))
                || approx_eq(failures as f64, number))
        }
        "c" => {
            struct ClaimNumbers {
                value: Option<f64>,
                se: Option<f64>,
                jobs: Option<i64>,
                statement: String,
                scope: Option<String>,
                form: Option<String>,
                killed_by: Option<String>,
                count_behind: Option<String>,
            }
            let row: Option<ClaimNumbers> = conn
                .query_row(
                    "SELECT value, se, jobs, statement, scope, form, killed_by, count_behind \
                     FROM claim WHERE id = ?1",
                    [rec_id],
                    |r| {
                        Ok(ClaimNumbers {
                            value: r.get(0)?,
                            se: r.get(1)?,
                            jobs: r.get(2)?,
                            statement: r.get(3)?,
                            scope: r.get(4)?,
                            form: r.get(5)?,
                            killed_by: r.get(6)?,
                            count_behind: r.get(7)?,
                        })
                    },
                )
                .optional()?;
            let Some(cn) = row else {
                return Ok(false);
            };
            if cn.value.is_some_and(|v| approx_eq(v, number))
                || cn.se.is_some_and(|s| approx_eq(s, number))
                || cn.jobs.is_some_and(|j| approx_eq(j as f64, number))
            {
                return Ok(true);
            }
            for text_field in [
                Some(cn.statement.as_str()),
                cn.scope.as_deref(),
                cn.form.as_deref(),
                cn.killed_by.as_deref(),
                cn.count_behind.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if text_contains_number(text_field, number) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "l" => {
            let row: Option<(Option<f64>, Option<String>)> = conn
                .query_row(
                    "SELECT agent_seconds, result_hash FROM leg WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((agent_seconds, result_hash)) = row else {
                return Ok(false);
            };
            if let Some(&ceil) = leg_ceilings.get(rec_id) {
                if approx_eq(f64::from(ceil), number) {
                    return Ok(true);
                }
            }
            if agent_seconds.is_some_and(|s| approx_eq(s, number)) {
                return Ok(true);
            }
            if let Some(hash) = result_hash {
                if let Ok(bytes) = ledger.read_blob(&hash) {
                    if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                        if json_contains_number(&val, number) {
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        }
        "v" => {
            let row: Option<(f64, f64, i64, i64, String)> = conn
                .query_row(
                    "SELECT mean, se, jobs_used, protocol_version, plan FROM verdict WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((mean, se, jobs_used, proto, plan_json)) = row else {
                return Ok(false);
            };
            if approx_eq(mean, number)
                || approx_eq(se, number)
                || approx_eq(jobs_used as f64, number)
                || approx_eq(proto as f64, number)
            {
                return Ok(true);
            }
            if let Ok(plan_val) = serde_json::from_str::<Value>(&plan_json) {
                if json_contains_number(&plan_val, number) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "t" => {
            struct TrialNumbers {
                idx: i64,
                score: Option<f64>,
                age: Option<f64>,
                setup: Option<f64>,
                temp: Option<f64>,
                secs: Option<f64>,
                counters: Option<String>,
            }
            let row: Option<TrialNumbers> = conn
                .query_row(
                    "SELECT idx, score, process_age_s, setup_s, start_temp_c, seconds, counters \
                     FROM trial WHERE id = ?1",
                    [rec_id],
                    |r| {
                        Ok(TrialNumbers {
                            idx: r.get(0)?,
                            score: r.get(1)?,
                            age: r.get(2)?,
                            setup: r.get(3)?,
                            temp: r.get(4)?,
                            secs: r.get(5)?,
                            counters: r.get(6)?,
                        })
                    },
                )
                .optional()?;
            let Some(tn) = row else {
                return Ok(false);
            };
            if approx_eq(tn.idx as f64, number)
                || tn.score.is_some_and(|v| approx_eq(v, number))
                || tn.age.is_some_and(|v| approx_eq(v, number))
                || tn.setup.is_some_and(|v| approx_eq(v, number))
                || tn.temp.is_some_and(|v| approx_eq(v, number))
                || tn.secs.is_some_and(|v| approx_eq(v, number))
            {
                return Ok(true);
            }
            if let Some(c_json) = tn.counters {
                if let Ok(val) = serde_json::from_str::<Value>(&c_json) {
                    if json_contains_number(&val, number) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        "j" => {
            let row: Option<(i64, i64, Option<f64>, Option<f64>)> = conn
                .query_row(
                    "SELECT priority, protocol_version, wait_s, held_s FROM job WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((prio, proto, wait_s, held_s)) = row else {
                return Ok(false);
            };
            Ok(approx_eq(prio as f64, number)
                || approx_eq(proto as f64, number)
                || wait_s.is_some_and(|v| approx_eq(v, number))
                || held_s.is_some_and(|v| approx_eq(v, number)))
        }
        "s" => {
            let proto: Option<i64> = conn
                .query_row(
                    "SELECT protocol_version FROM series WHERE id = ?1",
                    [rec_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(proto.is_some_and(|p| approx_eq(p as f64, number)))
        }
        "p" => {
            let row: Option<(Option<f64>, Option<f64>)> = conn
                .query_row("SELECT value, se FROM piece WHERE id = ?1", [rec_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let Some((val, se)) = row else {
                return Ok(false);
            };
            Ok(val.is_some_and(|v| approx_eq(v, number))
                || se.is_some_and(|s| approx_eq(s, number)))
        }
        "x" => {
            let row: Option<(f64, f64, f64, f64)> = conn
                .query_row(
                    "SELECT local_mean, official_mean, offset_value, error FROM calibration WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((lm, om, off, err)) = row else {
                return Ok(false);
            };
            Ok(approx_eq(lm, number)
                || approx_eq(om, number)
                || approx_eq(off, number)
                || approx_eq(err, number))
        }
        "u" => {
            let row: Option<(String, String, Option<String>)> = conn
                .query_row(
                    "SELECT scores, pieces, note_hash FROM public_item WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((scores_json, pieces_json, note_hash)) = row else {
                return Ok(false);
            };
            if let Ok(val) = serde_json::from_str::<Value>(&scores_json) {
                if json_contains_number(&val, number) {
                    return Ok(true);
                }
            }
            if let Ok(val) = serde_json::from_str::<Value>(&pieces_json) {
                if json_contains_number(&val, number) {
                    return Ok(true);
                }
            }
            if let Some(hash) = note_hash {
                if let Ok(bytes) = ledger.read_blob(&hash) {
                    let s = String::from_utf8_lossy(&bytes);
                    if text_contains_number(&s, number) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        "g" => goal_holds_number(ledger, rec_id, number),
        "m" => {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT plan_hash, costs FROM plan WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((plan_hash, costs)) = row else {
                return Ok(false);
            };
            if let Some(c) = costs {
                if let Ok(val) = serde_json::from_str::<Value>(&c) {
                    if json_contains_number(&val, number) {
                        return Ok(true);
                    }
                }
            }
            if let Ok(bytes) = ledger.read_blob(&plan_hash) {
                let s = String::from_utf8_lossy(&bytes);
                if text_contains_number(&s, number) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "k" => {
            let row: Option<(i64, i64, Option<i64>)> = conn
                .query_row(
                    "SELECT version, audit_uses, audit_uses_max FROM judge WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((ver, uses, uses_max)) = row else {
                return Ok(false);
            };
            Ok(approx_eq(ver as f64, number)
                || approx_eq(uses as f64, number)
                || uses_max.is_some_and(|m| approx_eq(m as f64, number)))
        }
        "z" => {
            let mech: Option<String> = conn
                .query_row(
                    "SELECT mechanism FROM exploit WHERE id = ?1",
                    [rec_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(mech.is_some_and(|m| text_contains_number(&m, number)))
        }
        "o" => {
            let row: Option<(f64, Option<i64>)> = conn
                .query_row(
                    "SELECT value, horizon_s FROM observation WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row.is_some_and(|(v, h)| {
                approx_eq(v, number) || h.is_some_and(|hs| approx_eq(hs as f64, number))
            }))
        }
        _ => Ok(false),
    }
}

fn record_class_if_visible(
    ledger: &Ledger,
    rec_id: &str,
    vendor_clearance: PrivacyClass,
    family: &str,
) -> Result<PrivacyClass> {
    let gate = DispatchGate::new(vendor_clearance, family);
    let rc = gate.check_record(ledger, rec_id)?;
    Ok(rc.level())
}

fn record_exists_and_visible_for_question(
    ledger: &Ledger,
    rec_id: &str,
    q: &QuestionRow,
) -> Result<bool> {
    let family = q.sealed_to.as_deref().unwrap_or("");
    let gate = DispatchGate {
        vendor_clearance: q.class,
        family: family.to_string(),
        leg_id: None,
        question_id: Some(q.id.clone()),
    };
    Ok(gate.check_record(ledger, rec_id).is_ok())
}

fn commit_exists_in_ledger(ledger: &Ledger, commit: &str) -> Result<bool> {
    let found: i64 = ledger.connection().query_row(
        "SELECT EXISTS(\
            SELECT 1 FROM artifact WHERE commit_hash = ?1 \
            UNION SELECT 1 FROM base WHERE commit_hash = ?1 \
            UNION SELECT 1 FROM leg WHERE commit_hash = ?1 OR base_commit = ?1 \
            UNION SELECT 1 FROM job WHERE commit_hash = ?1\
         )",
        params![commit],
        |r| r.get(0),
    )?;
    Ok(found != 0)
}

fn split_id(id: &str) -> Option<(&str, u64)> {
    let pos = id.find(|c: char| c.is_ascii_digit())?;
    if pos == 0 {
        return None;
    }
    let prefix = &id[..pos];
    let rest = &id[pos..];
    if !prefix.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let n = rest.parse::<u64>().ok()?;
    Some((prefix, n))
}

fn text_contains_number(text: &str, target: f64) -> bool {
    let empty = BTreeSet::new();
    for line in text.lines() {
        for num in extract_numbers_in_line(line, &empty) {
            if approx_eq(num.value, target) {
                return true;
            }
        }
    }
    false
}

fn json_contains_number(val: &Value, target: f64) -> bool {
    match val {
        Value::Number(n) => n.as_f64().is_some_and(|v| approx_eq(v, target)),
        Value::String(s) => text_contains_number(s, target),
        Value::Array(arr) => arr.iter().any(|item| json_contains_number(item, target)),
        Value::Object(map) => map.values().any(|v| json_contains_number(v, target)),
        Value::Null | Value::Bool(_) => false,
    }
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * (1.0 + a.abs().max(b.abs()))
}

fn matches_topics(claim: &ClaimRow, filters: &BTreeSet<String>) -> bool {
    if filters.is_empty() {
        return false;
    }
    if let Some(ref pool) = claim.pool {
        if filters.contains(&pool.trim().to_ascii_lowercase()) {
            return true;
        }
    }
    claim
        .topics
        .iter()
        .any(|t| filters.contains(&t.trim().to_ascii_lowercase()))
}

fn sanitize_single_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{:.1}", v)
    } else {
        // Trim trailing zeros cleanly while preserving readability.
        let s = format!("{v:.6}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        trimmed.to_string()
    }
}

/// Drops the blank lines that an empty slot leaves.
fn normalize_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_blank = false;
    let mut is_quote = false;
    for line in text.lines() {
        // What is quoted between two lines stays as it was written.
        if line == "-----" {
            is_quote = !is_quote;
        } else if is_quote {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let is_blank = line.trim().is_empty();
        if is_blank {
            if !prev_blank && !out.is_empty() {
                out.push('\n');
            }
            prev_blank = true;
        } else {
            out.push_str(line.trim_end());
            out.push('\n');
            prev_blank = false;
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}
