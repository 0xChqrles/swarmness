//! Goal charter parsing, validation, lifecycle transitions, `--from-pack` derivation,
//! and pre-leg start gates (`docs/spec/11-goals-and-judges.md` §3 & §13.4, M5-01, M5-T02, M5-T14).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{HxCoreError, Result};
use crate::ledger::{EventRecord, Ledger};
use crate::pack::{Pack, FORBIDDEN_ACTION_CLASSES};
use crate::privacy::PrivacyClass;

/// Default share of a goal's quota_share allocated to automated strategist wake-ups
/// (`docs/spec/12-strategist-and-owner-loop.md` §4.2, D60).
pub const DEFAULT_STRATEGIST_SHARE: f64 = 0.05;

fn default_charter_class() -> String {
    "private".to_string()
}

fn default_action_mode() -> ActionMode {
    ActionMode::Manual
}

/// Authority mode for the optional owner-side strategist (`12-strategist-and-owner-loop.md` §5.1, D61).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StrategistMode {
    /// Every strategist action (`ask`, `pin`, `drop`, `reopen`) stages as a proposal waiting for owner acceptance.
    #[default]
    Propose,
    /// `ask` files directly as `question` (`origin: "strategist"`) up to daily & queue caps; `pin`/`drop`/`reopen` still stage.
    File,
}

impl StrategistMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Propose => "propose",
            Self::File => "file",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "propose" => Ok(Self::Propose),
            "file" => Ok(Self::File),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid strategist mode '{other}': expected 'propose' or 'file'"
            ))),
        }
    }
}

/// Optional `[strategist]` section of a charter TOML (`12-strategist-and-owner-loop.md` §3 & §5.1, D59/D61).
///
/// Off by default (`enabled = false`, `mode = "propose"`, `provider = None`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterStrategist {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub mode: StrategistMode,
    #[serde(default)]
    pub provider: Option<String>,
}

/// Whose preference counts on a goal of taste (`11-goals-and-judges.md` §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasteOf {
    Owner,
    NamedReaders,
    Audience,
}

impl TasteOf {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::NamedReaders => "named_readers",
            Self::Audience => "audience",
        }
    }
}

/// How an action is executed (`11-goals-and-judges.md` §3 & §11.4).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionMode {
    #[default]
    Manual,
    Interface,
}

impl ActionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Interface => "interface",
        }
    }
}

/// Lifecycle state of a goal charter (`11-goals-and-judges.md` §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CharterState {
    Draft,
    Active,
    Done,
    Ended,
    Stopped,
}

impl CharterState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Done => "done",
            Self::Ended => "ended",
            Self::Stopped => "stopped",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "draft" => Ok(Self::Draft),
            "active" => Ok(Self::Active),
            "done" => Ok(Self::Done),
            "ended" => Ok(Self::Ended),
            "stopped" => Ok(Self::Stopped),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid charter state '{other}'"
            ))),
        }
    }

    /// Valid transitions: `draft -> active | stopped`, `active -> done | ended | stopped`.
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Draft, Self::Active | Self::Stopped)
                | (Self::Active, Self::Done | Self::Ended | Self::Stopped)
        )
    }
}

/// `[goal]` section of a charter TOML (`11-goals-and-judges.md` §3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterGoal {
    pub statement: String,
    #[serde(default)]
    pub taste_of: Option<TasteOf>,
    #[serde(default)]
    pub horizon: Option<String>,
    #[serde(default = "default_charter_class")]
    pub class: String,
}

/// Operational `done_rule` written when the owner adopts a measurement plan (`11-goals-and-judges.md` §3 & §4.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoneRule {
    pub metric: String,
    pub op: String,
    pub value: f64,
    pub origin: String,
    pub rung: String,
}

impl DoneRule {
    /// Validate that `done_rule` names a metric of rung `outcome` and origin `measured`, `observed`,
    /// or `owner` (never `graded`, never `local`/`leading`).
    pub fn validate(&self) -> Result<()> {
        if self.metric.trim().is_empty() {
            return Err(HxCoreError::Epistemic(
                "done_rule.metric must not be empty".to_string(),
            ));
        }
        if !matches!(self.op.as_str(), ">=" | "<=" | ">" | "<" | "==") {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule.op '{}' must be one of >=, <=, >, <, ==",
                self.op
            )));
        }
        if !self.value.is_finite() {
            return Err(HxCoreError::Epistemic(
                "done_rule.value must be finite".to_string(),
            ));
        }
        if !matches!(self.origin.as_str(), "measured" | "observed" | "owner") {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule.origin '{}' refused: must be 'measured', 'observed', or 'owner' (never 'graded')",
                self.origin
            )));
        }
        if self.rung != "outcome" {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule.rung '{}' refused: must be 'outcome' (never 'local' or 'leading')",
                self.rung
            )));
        }
        Ok(())
    }

    /// Evaluate whether `observed_value` satisfies this rule's comparison operator.
    pub fn satisfied_by_value(&self, observed_value: f64) -> bool {
        if !observed_value.is_finite() {
            return false;
        }
        match self.op.as_str() {
            ">=" => observed_value + 1e-12 >= self.value,
            "<=" => observed_value - 1e-12 <= self.value,
            ">" => observed_value > self.value,
            "<" => observed_value < self.value,
            "==" => (observed_value - self.value).abs() <= 1e-9,
            _ => false,
        }
    }
}

/// `[done]` section of a charter TOML (`11-goals-and-judges.md` §3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterDone {
    pub text: String,
    #[serde(default)]
    pub rule: Option<DoneRule>,
}

/// `[budget]` section of a charter TOML (`11-goals-and-judges.md` §3, `12-strategist-and-owner-loop.md` §4.2).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterBudget {
    #[serde(default)]
    pub quota_share: BTreeMap<String, f64>,
    #[serde(default)]
    pub grading_share: Option<f64>,
    #[serde(default)]
    pub strategist_share: Option<f64>,
    #[serde(default)]
    pub evaluator_hours: Option<f64>,
    #[serde(default)]
    pub owner_minutes_per_week: Option<f64>,
    #[serde(default)]
    pub money: f64,
}

impl CharterBudget {
    /// Returns the configured `strategist_share`, or [`DEFAULT_STRATEGIST_SHARE`] (`0.05`) when omitted.
    pub fn effective_strategist_share(&self) -> f64 {
        self.strategist_share.unwrap_or(DEFAULT_STRATEGIST_SHARE)
    }
}

/// One `[[action]]` entry allowed in the world (`11-goals-and-judges.md` §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterAction {
    #[serde(rename = "type")]
    pub action_type: String,
    #[serde(default = "default_action_mode")]
    pub mode: ActionMode,
    #[serde(default)]
    pub max_per_day: Option<u64>,
    #[serde(default)]
    pub max_total: Option<u64>,
}

/// `[forbidden]` section of a charter TOML (`11-goals-and-judges.md` §3).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterForbidden {
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub extra: Vec<String>,
}

/// One `[[limit]]` entry in the owner's words (`11-goals-and-judges.md` §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterLimit {
    pub text: String,
}

/// Full parsed goal charter (`11-goals-and-judges.md` §3, D42; `12-strategist-and-owner-loop.md`, D59–D64).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Charter {
    pub goal: CharterGoal,
    pub done: CharterDone,
    #[serde(default)]
    pub budget: CharterBudget,
    #[serde(default)]
    pub action: Vec<CharterAction>,
    #[serde(default)]
    pub forbidden: CharterForbidden,
    #[serde(default)]
    pub limit: Vec<CharterLimit>,
    #[serde(default)]
    pub strategist: CharterStrategist,
}

/// Evidence presented when closing a goal as `done` (`hx goal close`, M5-T14).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoneEvidence {
    pub metric: String,
    pub value: f64,
    pub origin: String,
    pub rung: String,
    pub record_id: Option<String>,
}

/// Parses and validates a charter TOML string (`11-goals-and-judges.md` §3, D42).
///
/// Refuses:
/// - empty `goal.statement` or `done.text`,
/// - invalid privacy class,
/// - invalid or negative budget fields,
/// - an action type listed in BOTH `[[action]]` and `[forbidden] types`,
/// - an action type matching one of the core's fixed forbidden classes,
/// - empty `[[limit]]` text,
/// - invalid `done.rule` (e.g. origin `graded` or rung `local`/`leading`).
pub fn parse_and_validate_charter(raw_toml: &str) -> Result<Charter> {
    let charter: Charter = toml::from_str(raw_toml)?;
    validate_charter(&charter)?;
    Ok(charter)
}

/// Validates a parsed [`Charter`] struct.
pub fn validate_charter(charter: &Charter) -> Result<()> {
    if charter.goal.statement.trim().is_empty() {
        return Err(HxCoreError::Epistemic(
            "charter_invalid: goal.statement must not be empty".to_string(),
        ));
    }
    if charter.done.text.trim().is_empty() {
        return Err(HxCoreError::Epistemic(
            "charter_invalid: done.text must not be empty".to_string(),
        ));
    }
    PrivacyClass::parse(&charter.goal.class)?;

    // Budget checks
    for (prov, &share) in &charter.budget.quota_share {
        if prov.trim().is_empty() || !share.is_finite() || share <= 0.0 || share > 1.0 {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: budget.quota_share['{prov}'] = {share} must be in (0, 1]"
            )));
        }
    }
    if let Some(gs) = charter.budget.grading_share {
        if !gs.is_finite() || !(0.0..=1.0).contains(&gs) {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: budget.grading_share = {gs} must be in [0, 1]"
            )));
        }
    }
    if let Some(ss) = charter.budget.strategist_share {
        if !ss.is_finite() || !(0.0..=1.0).contains(&ss) {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: budget.strategist_share = {ss} must be in [0, 1]"
            )));
        }
    }
    if let Some(ref prov) = charter.strategist.provider {
        let p = prov.trim();
        if p.is_empty() || crate::privacy::family_for_provider(p).is_none() {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: strategist.provider '{prov}' must be one of 'claude', 'codex', or 'agy'"
            )));
        }
    }
    if let Some(eh) = charter.budget.evaluator_hours {
        if !eh.is_finite() || eh < 0.0 {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: budget.evaluator_hours = {eh} must be finite and >= 0"
            )));
        }
    }
    if let Some(om) = charter.budget.owner_minutes_per_week {
        if !om.is_finite() || om < 0.0 {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: budget.owner_minutes_per_week = {om} must be finite and >= 0"
            )));
        }
    }
    if !charter.budget.money.is_finite() || charter.budget.money < 0.0 {
        return Err(HxCoreError::Epistemic(format!(
            "charter_invalid: budget.money = {} must be finite and >= 0",
            charter.budget.money
        )));
    }

    // Action & forbidden overlap check (Spec 11 §3, M5-T19).
    let forbidden_set: BTreeSet<String> = charter
        .forbidden
        .types
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut seen_actions: BTreeSet<String> = BTreeSet::new();
    for act in &charter.action {
        let t = act.action_type.trim().to_ascii_lowercase();
        if t.is_empty() {
            return Err(HxCoreError::Epistemic(
                "charter_invalid: action.type must not be empty".to_string(),
            ));
        }
        if !seen_actions.insert(t.clone()) {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: duplicate allowed action type '{t}'"
            )));
        }
        if forbidden_set.contains(&t) {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: action type '{t}' is listed as both allowed and forbidden"
            )));
        }
        if FORBIDDEN_ACTION_CLASSES.contains(&t.as_str()) {
            return Err(HxCoreError::Epistemic(format!(
                "charter_invalid: action type '{t}' is a permanently forbidden class"
            )));
        }
    }

    for lim in &charter.limit {
        if lim.text.trim().is_empty() {
            return Err(HxCoreError::Epistemic(
                "charter_invalid: limit.text must not be empty".to_string(),
            ));
        }
    }

    if let Some(ref rule) = charter.done.rule {
        rule.validate()?;
        if rule.origin == "owner" && charter.goal.taste_of.is_none() {
            return Err(HxCoreError::Epistemic(
                "charter_invalid: goal.taste_of is required when done_rule has origin 'owner'"
                    .to_string(),
            ));
        }
    }

    Ok(())
}

/// Validates taste-goal charter requirements when adopting a plan whose outcome has origin
/// `owner` or `graded` (`11-goals-and-judges.md` §3, Q14).
pub fn validate_charter_for_taste_goal(charter: &Charter, outcome_origin: &str) -> Result<()> {
    if matches!(outcome_origin, "owner" | "graded") {
        if charter.goal.taste_of.is_none() {
            return Err(HxCoreError::Epistemic(
                "charter_invalid: taste_of is required when outcome origin is 'owner' or 'graded'"
                    .to_string(),
            ));
        }
        match charter.budget.owner_minutes_per_week {
            Some(m) if m.is_finite() && m > 0.0 => {}
            _ => {
                return Err(HxCoreError::Epistemic(
                    "charter_invalid: budget.owner_minutes_per_week (> 0) is required for goals of taste"
                        .to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Builds a charter for an existing `program` pack (`hx goal new --from-pack`, Spec 11 §3 & §14.1).
pub fn charter_from_pack(pack: &Pack) -> Charter {
    let dir_word = if pack.manifest.pack.score_direction == "lower" {
        "Lower"
    } else {
        "Raise"
    };
    let unit_part = pack
        .manifest
        .pack
        .unit
        .as_deref()
        .map(|u| format!(" ({u})"))
        .unwrap_or_default();

    let mut quota_share = BTreeMap::new();
    quota_share.insert("claude".to_string(), 1.0);
    quota_share.insert("codex".to_string(), 1.0);
    quota_share.insert("agy".to_string(), 1.0);

    Charter {
        goal: CharterGoal {
            statement: format!(
                "{dir_word} the official score{unit_part} on pack '{}'.",
                pack.manifest.pack.name
            ),
            taste_of: None,
            horizon: None,
            class: "private".to_string(),
        },
        done: CharterDone {
            text: format!(
                "Reach the live official pass mark on pack '{}'.",
                pack.manifest.pack.name
            ),
            rule: None,
        },
        budget: CharterBudget {
            quota_share,
            grading_share: Some(0.0),
            strategist_share: None,
            evaluator_hours: None,
            owner_minutes_per_week: Some(30.0),
            money: 0.0,
        },
        action: vec![CharterAction {
            action_type: "submit".to_string(),
            mode: ActionMode::Manual,
            max_per_day: None,
            max_total: None,
        }],
        forbidden: CharterForbidden::default(),
        limit: Vec::new(),
        strategist: CharterStrategist::default(),
    }
}

/// Records a new charter in `draft` state (`hx goal new`). Owner-only (D42).
///
/// Stores the raw TOML verbatim as a blob so `goal.statement` and `done.text` are preserved
/// byte-for-byte.
pub fn record_charter(
    ledger: &mut Ledger,
    goal_id: &str,
    raw_toml: &str,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may record a charter, got by='{by}' (D42)"
        )));
    }
    let charter = parse_and_validate_charter(raw_toml)?;
    let blob = ledger.store_blob(raw_toml.as_bytes())?;
    let mut data = json!({
        "id": goal_id,
        "charter": blob,
        "state": CharterState::Draft.as_str(),
        "class": charter.goal.class,
    });
    if let Some(ref h) = charter.goal.horizon {
        data.as_object_mut()
            .unwrap()
            .insert("horizon".to_string(), json!(h));
    }
    ledger.append("charter.recorded", by, data)
}

/// Loads a charter's state, parsed [`Charter`], raw blob text, and optional `done_rule` from `ledger`.
pub fn load_charter(
    ledger: &Ledger,
    goal_id: &str,
) -> Result<(CharterState, Charter, String, Option<DoneRule>)> {
    let row: Option<(String, String, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT state, charter, done_rule FROM goal WHERE id = ?1",
            [goal_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (state_s, charter_blob, done_rule_json) =
        row.ok_or_else(|| HxCoreError::NotFound(format!("goal '{goal_id}'")))?;
    let state = CharterState::parse(&state_s)?;
    let bytes = ledger.read_blob(&charter_blob)?;
    let raw_toml = String::from_utf8(bytes).map_err(|e| HxCoreError::BlobIntegrity {
        hash: charter_blob,
        message: format!("charter blob is not valid UTF-8: {e}"),
    })?;
    let charter = parse_and_validate_charter(&raw_toml)?;
    let done_rule = match done_rule_json {
        Some(s) => Some(serde_json::from_str::<DoneRule>(&s)?),
        None => charter.done.rule.clone(),
    };
    Ok((state, charter, raw_toml, done_rule))
}

/// Amends an existing charter (`hx goal amend`). Owner-only (D42).
///
/// Returns `(event, supersedes_judge)` where `supersedes_judge` is `true` whenever `[done]`,
/// `[[action]]`, `[forbidden]`, or `[[limit]]` changed (`11-goals-and-judges.md` §3).
pub fn amend_charter(
    ledger: &mut Ledger,
    goal_id: &str,
    new_raw_toml: &str,
    reason: &str,
    by: &str,
) -> Result<(EventRecord, bool)> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may amend a charter, got by='{by}' (D42)"
        )));
    }
    let (state, old_charter, _, _) = load_charter(ledger, goal_id)?;
    if matches!(
        state,
        CharterState::Done | CharterState::Ended | CharterState::Stopped
    ) {
        return Err(HxCoreError::Epistemic(format!(
            "cannot amend goal '{goal_id}' in terminal state '{}'",
            state.as_str()
        )));
    }
    let new_charter = parse_and_validate_charter(new_raw_toml)?;
    let supersedes_judge = old_charter.done != new_charter.done
        || old_charter.action != new_charter.action
        || old_charter.forbidden != new_charter.forbidden
        || old_charter.limit != new_charter.limit;

    let blob = ledger.store_blob(new_raw_toml.as_bytes())?;
    let mut data = json!({
        "id": goal_id,
        "charter": blob,
        "class": new_charter.goal.class,
        "reason": reason,
    });
    if let Some(ref h) = new_charter.goal.horizon {
        data.as_object_mut()
            .unwrap()
            .insert("horizon".to_string(), json!(h));
    }
    let ev = ledger.append("charter.changed", by, data)?;
    Ok((ev, supersedes_judge))
}

/// Transitions a goal to `done`, `ended`, or `stopped` (`hx goal close`). Owner-only.
///
/// For `CharterState::Done`, refuses unless `evidence` exists with the exact metric, origin
/// (`measured`/`observed`/`owner`, NEVER `graded`), and rung (`outcome`, NEVER `local`/`leading`)
/// required by the charter's `done_rule`, and satisfies the rule's threshold (M5-T14).
pub fn close_charter(
    ledger: &mut Ledger,
    goal_id: &str,
    target_state: CharterState,
    evidence: Option<&DoneEvidence>,
    reason: Option<&str>,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may close a charter, got by='{by}' (D42)"
        )));
    }
    if !matches!(
        target_state,
        CharterState::Done | CharterState::Ended | CharterState::Stopped
    ) {
        return Err(HxCoreError::Epistemic(format!(
            "close_charter target state must be 'done', 'ended', or 'stopped', got '{}'",
            target_state.as_str()
        )));
    }
    let (current_state, _, _, done_rule) = load_charter(ledger, goal_id)?;
    if !current_state.can_transition_to(target_state) {
        return Err(HxCoreError::Epistemic(format!(
            "cannot transition goal '{goal_id}' from '{}' to '{}'",
            current_state.as_str(),
            target_state.as_str()
        )));
    }

    if target_state == CharterState::Done {
        let rule = done_rule.ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "cannot mark goal '{goal_id}' done: no done_rule has been adopted"
            ))
        })?;
        rule.validate()?;

        let ev = evidence.ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "cannot mark goal '{goal_id}' done: missing evidence meeting done_rule"
            ))
        })?;
        if ev.metric != rule.metric {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule refused: evidence metric '{}' does not match required metric '{}'",
                ev.metric, rule.metric
            )));
        }
        if ev.origin == "graded" || ev.origin != rule.origin {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule refused: evidence origin '{}' does not satisfy required origin '{}' (graded never satisfies done, D50)",
                ev.origin, rule.origin
            )));
        }
        if ev.rung != "outcome" || ev.rung != rule.rung {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule refused: evidence rung '{}' does not satisfy required rung '{}' (local/leading never satisfy done, D50)",
                ev.rung, rule.rung
            )));
        }
        if !rule.satisfied_by_value(ev.value) {
            return Err(HxCoreError::Epistemic(format!(
                "done_rule refused: evidence value {} does not satisfy {} {}",
                ev.value, rule.op, rule.value
            )));
        }
    }

    let mut data = json!({
        "id": goal_id,
        "state": target_state.as_str(),
    });
    if let Some(r) = reason {
        data.as_object_mut()
            .unwrap()
            .insert("reason".to_string(), json!(r));
    }
    ledger.append("charter.changed", by, data)
}

/// Checks the M5 pre-leg start gates (`no_charter`, `no_judge`, `goal_closed`)
/// (`11-goals-and-judges.md` §3 & §13.4, `05-work-lifecycle.md` §10.1, M5-T02).
pub fn check_goal_start_gate(
    ledger: &Ledger,
    goal_id: Option<&str>,
    question_kind: &str,
    is_grading_session: bool,
) -> Result<()> {
    let Some(gid) = goal_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(HxCoreError::Epistemic(
            "no_charter: no goal charter recorded (D42)".to_string(),
        ));
    };

    let state_opt: Option<String> = ledger
        .connection()
        .query_row("SELECT state FROM goal WHERE id = ?1", [gid], |r| r.get(0))
        .optional()?;
    let Some(state_s) = state_opt else {
        return Err(HxCoreError::Epistemic(format!(
            "no_charter: goal '{gid}' has no recorded charter (D42)"
        )));
    };
    let state = CharterState::parse(&state_s)?;

    match state {
        CharterState::Done | CharterState::Ended | CharterState::Stopped => {
            Err(HxCoreError::Epistemic(format!(
                "goal_closed: goal '{gid}' is in terminal state '{}'",
                state.as_str()
            )))
        }
        CharterState::Draft => {
            if !is_grading_session && question_kind == "measure-design" {
                Ok(())
            } else {
                Err(HxCoreError::Epistemic(format!(
                    "no_judge: goal '{gid}' is in 'draft'; only 'measure-design' legs may start"
                )))
            }
        }
        CharterState::Active => {
            let has_locked: i64 = ledger.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM judge WHERE goal = ?1 AND state = 'locked')",
                [gid],
                |r| r.get(0),
            )?;
            if has_locked != 0 {
                return Ok(());
            }
            if is_grading_session
                || matches!(question_kind, "measure-design" | "judge-build" | "break")
            {
                Ok(())
            } else {
                Err(HxCoreError::Epistemic(format!(
                    "no_judge: goal '{gid}' has no locked judge; '{question_kind}' leg cannot start"
                )))
            }
        }
    }
}
