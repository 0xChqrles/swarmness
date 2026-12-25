//! Multi-account subscription pools, per-slot `%` quota allocation, fleet resource dial,
//! and pure deterministic usage-driven smart routing (`docs/spec/13-account-pools-and-routing.md`,
//! D65–D67).
//!
//! All ledger persistence uses the existing append-only `control.changed` event and SQLite
//! `state` table (`slot:<slot_id>`, `routing_rule:<rule_id>`, `fleet:config`), requiring zero
//! breaking SQLite schema changes.

use std::cmp::Ordering;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{HxCoreError, Result};
use crate::ledger::{EventRecord, Ledger};
use crate::privacy::{
    compute_vendor_clearance, family_for_provider, PrivacyClass, VendorClearance,
};

/// Default per-slot quota share percentage (`85.0%` -> effective reserve `0.15`, matching D32).
pub const DEFAULT_SLOT_SHARE_PCT: f64 = 85.0;

/// Default maximum concurrent legs per slot (D34).
pub const DEFAULT_SLOT_MAX_CONCURRENT: u32 = 1;

/// Default fleet-wide concurrent leg ceiling (D27, D66).
pub const DEFAULT_FLEET_MAX_TOTAL_LEGS: u32 = 3;

/// Default reset-window duration (7 days in seconds) used for urgency boost when a caller
/// supplies `seconds_until_reset` without `window_duration_secs`.
pub const DEFAULT_WINDOW_DURATION_SECS: i64 = 7 * 86_400;

/// Maximum fractional urgency boost (+20%) applied to slots whose reset window is about to expire.
pub const MAX_RESET_URGENCY_BOOST: f64 = 0.20;

/// Ledger `state` key prefix for provider slots (`control.changed`).
pub const SLOT_STATE_PREFIX: &str = "slot:";

/// Ledger `state` key prefix for routing rules (`control.changed`).
pub const ROUTING_RULE_STATE_PREFIX: &str = "routing_rule:";

/// Ledger `state` key for fleet resource configuration (`control.changed`).
pub const FLEET_CONFIG_STATE_KEY: &str = "fleet:config";

/// Valid question kinds accepted by [`RoutingRule::question_kind`] (besides wildcard `"*"`).
pub const VALID_ROUTING_QUESTION_KINDS: &[&str] = &[
    "*",
    "account",
    "build",
    "lift",
    "combine",
    "measure-design",
    "judge-build",
    "break",
];

/// Valid model families.
const VALID_FAMILIES: &[&str] = &["claude", "gpt", "gemini"];

/// Valid vendor identifiers.
const VALID_VENDORS: &[&str] = &["claude", "codex", "agy"];

/// Secret/API-key substrings forbidden anywhere in slot or routing-rule metadata (D30, D65).
const FORBIDDEN_SECRET_PATTERNS: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-live-",
    "sk-test-",
    "aiza",
    "anthropic_api_key",
    "openai_api_key",
    "gemini_api_key",
    "google_api_key",
    "codex_api_key",
    "bearer ",
    "api_key=",
    "apikey=",
    "access_token=",
    "refresh_token=",
    "id_token=",
    "password=",
    "secret=",
    "-----begin ",
];

// ---------------------------------------------------------------------------
// Data models (D65, D66)
// ---------------------------------------------------------------------------

/// Named subscription slot bound to one official, unmodified vendor CLI (D65).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderSlot {
    pub slot_id: String,
    pub vendor: String,
    pub family: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub profile_dir: Option<String>,
    pub share_pct: f64,
    pub enabled: bool,
    pub max_concurrent: u32,
}

impl ProviderSlot {
    /// Creates a validated slot with sensible defaults (`share_pct = 85.0`, `enabled = true`,
    /// `max_concurrent = 1`) and canonical `family` derived from `vendor`.
    pub fn new(slot_id: impl Into<String>, vendor: impl Into<String>) -> Result<Self> {
        let vendor = vendor.into();
        let family = family_for_provider(&vendor)
            .ok_or_else(|| {
                HxCoreError::Epistemic(format!(
                    "invalid slot vendor '{vendor}': expected 'claude', 'codex', or 'agy' (D65)"
                ))
            })?
            .to_string();
        let slot = Self {
            slot_id: slot_id.into(),
            vendor,
            family,
            model: None,
            profile_dir: None,
            share_pct: DEFAULT_SLOT_SHARE_PCT,
            enabled: true,
            max_concurrent: DEFAULT_SLOT_MAX_CONCURRENT,
        };
        slot.validate()?;
        Ok(slot)
    }

    /// Constructs the default single fallback slot (`<vendor>:default`) for a vendor.
    pub fn default_for_vendor(vendor: &str) -> Result<Self> {
        Self::new(format!("{vendor}:default"), vendor)
    }

    /// Validates all D65 invariants on this slot (fail-closed).
    pub fn validate(&self) -> Result<()> {
        validate_provider_slot(self)
    }

    /// Returns the fraction of the quota window the swarm may use (`share_pct / 100.0`).
    pub fn share_fraction(&self) -> f64 {
        if !self.share_pct.is_finite() {
            return 0.0;
        }
        (self.share_pct / 100.0).clamp(0.0, 1.0)
    }

    /// Returns the effective reserve held back for the owner (`1.0 - share_pct / 100.0`).
    pub fn effective_reserve(&self) -> f64 {
        (1.0 - self.share_fraction()).clamp(0.0, 1.0)
    }

    /// Returns `true` if `slot_id` is the implicit default fallback slot `<vendor>:default`.
    pub fn is_default_slot(&self) -> bool {
        self.slot_id == format!("{}:default", self.vendor)
    }
}

/// Fallback behavior when an explicit [`RoutingRule`] matches a task but no slot satisfying
/// the rule is currently eligible (D66).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RouteFallback {
    /// Fall back to usage-driven auto-balance across all other eligible slots.
    #[default]
    Auto,
    /// Do not dispatch to a non-preferred slot; return [`RouteDecisionMode::WaitingForPreferred`].
    Wait,
}

impl RouteFallback {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Wait => "wait",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "wait" => Ok(Self::Wait),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid route fallback '{other}': expected 'auto' or 'wait' (D66)"
            ))),
        }
    }
}

/// Explicit task-type routing override (D66, D67).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRule {
    pub rule_id: String,
    #[serde(default)]
    pub goal: Option<String>,
    pub question_kind: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub preferred_slot: Option<String>,
    #[serde(default)]
    pub preferred_family: Option<String>,
    #[serde(default)]
    pub preferred_model: Option<String>,
    #[serde(default)]
    pub fallback: RouteFallback,
    pub enabled: bool,
    #[serde(default)]
    pub note: Option<String>,
}

impl RoutingRule {
    /// Validates all D66/D67 invariants on this routing rule.
    pub fn validate(&self) -> Result<()> {
        validate_routing_rule(self)
    }

    /// Returns `true` if this rule matches `req` (`goal`, `question_kind`, `tag`).
    pub fn matches_request(&self, req: &RouteTaskRequest) -> bool {
        if !self.enabled {
            return false;
        }
        if let Some(ref g) = self.goal {
            if req.goal.as_deref() != Some(g.as_str()) {
                return false;
            }
        }
        if self.question_kind != "*" && self.question_kind != req.question_kind {
            return false;
        }
        if let Some(ref t) = self.tag {
            if req.tag.as_deref() != Some(t.as_str()) {
                return false;
            }
        }
        true
    }

    /// Specificity rank (`0..=7`):
    /// `goal+kind+tag (7) > goal+kind (6) > goal+*+tag (5) > goal+* (4) > kind+tag (3) > kind (2) > *+tag (1) > * (0)`.
    pub fn specificity(&self) -> u8 {
        let mut score = 0u8;
        if self.goal.is_some() {
            score += 4;
        }
        if self.question_kind != "*" {
            score += 2;
        }
        if self.tag.is_some() {
            score += 1;
        }
        score
    }

    /// Returns `true` if `slot` satisfies all non-`None` preference filters on this rule.
    pub fn matches_slot(&self, slot: &ProviderSlot) -> bool {
        if let Some(ref pref_slot) = self.preferred_slot {
            if &slot.slot_id != pref_slot {
                return false;
            }
        }
        if let Some(ref pref_fam) = self.preferred_family {
            if &slot.family != pref_fam {
                return false;
            }
        }
        if let Some(ref pref_model) = self.preferred_model {
            if slot.model.as_deref() != Some(pref_model.as_str()) {
                return false;
            }
        }
        true
    }
}

/// Fleet-wide parallelism dial and auto-balance toggle (D66).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetResourceConfig {
    pub max_total_legs: u32,
    pub auto_balance: bool,
}

impl Default for FleetResourceConfig {
    fn default() -> Self {
        Self {
            max_total_legs: DEFAULT_FLEET_MAX_TOTAL_LEGS,
            auto_balance: true,
        }
    }
}

impl FleetResourceConfig {
    pub fn validate(&self) -> Result<()> {
        if self.max_total_legs == 0 {
            return Err(HxCoreError::Epistemic(
                "invalid fleet config: max_total_legs must be >= 1 (D66)".to_string(),
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Validates an identifier matching `[a-z0-9:_-]{1,40}`.
pub fn validate_identifier(id: &str, label: &str) -> Result<()> {
    if id.is_empty() || id.len() > 40 {
        return Err(HxCoreError::Epistemic(format!(
            "invalid {label} '{id}': length must be 1..=40 matching [a-z0-9:_-]"
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b':' | b'_' | b'-'))
    {
        return Err(HxCoreError::Epistemic(format!(
            "invalid {label} '{id}': must match [a-z0-9:_-]{{1,40}}"
        )));
    }
    reject_secret_text(id, label)?;
    Ok(())
}

/// Rejects metadata strings containing API keys, bearer tokens, or credential patterns (D30, D65).
fn reject_secret_text(text: &str, field_name: &str) -> Result<()> {
    if text
        .bytes()
        .any(|b| b == 0 || b == b'\n' || b == b'\r' || b == b'\t')
    {
        return Err(HxCoreError::Epistemic(format!(
            "invalid {field_name}: control characters/newlines are not allowed"
        )));
    }
    let lower = text.to_ascii_lowercase();
    for pat in FORBIDDEN_SECRET_PATTERNS {
        if lower.contains(pat) {
            return Err(HxCoreError::Epistemic(format!(
                "secret_rejected: {field_name} appears to contain an API key or secret (D30, D65)"
            )));
        }
    }
    // Also reject standalone `sk-<16+ alnum>` style API keys while allowing benign words like `task-1`.
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, '/' | '=' | '"' | '\'')) {
        if let Some(rest) = token.strip_prefix("sk-") {
            if rest.len() >= 16
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(HxCoreError::Epistemic(format!(
                    "secret_rejected: {field_name} appears to contain an API key token (D30, D65)"
                )));
            }
        }
    }
    Ok(())
}

/// Validates a [`ProviderSlot`] against all D65 rules.
pub fn validate_provider_slot(slot: &ProviderSlot) -> Result<()> {
    validate_identifier(&slot.slot_id, "slot_id")?;

    if !VALID_VENDORS.contains(&slot.vendor.as_str()) {
        return Err(HxCoreError::Epistemic(format!(
            "invalid vendor '{}': expected one of 'claude', 'codex', 'agy' (D65)",
            slot.vendor
        )));
    }

    let expected_family = family_for_provider(&slot.vendor).unwrap_or("");
    if slot.family != expected_family {
        return Err(HxCoreError::Epistemic(format!(
            "invalid family '{}' for vendor '{}': expected '{}' (D65)",
            slot.family, slot.vendor, expected_family
        )));
    }

    if !slot.share_pct.is_finite() || !(0.0..=100.0).contains(&slot.share_pct) {
        return Err(HxCoreError::Epistemic(format!(
            "invalid share_pct '{}': must be finite and within 0.0..=100.0 (D65)",
            slot.share_pct
        )));
    }

    if slot.max_concurrent == 0 {
        return Err(HxCoreError::Epistemic(
            "invalid max_concurrent '0': must be >= 1 (D65)".to_string(),
        ));
    }

    if let Some(ref model) = slot.model {
        let trimmed = model.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(HxCoreError::Epistemic(
                "invalid slot model: must be non-empty and <= 120 chars".to_string(),
            ));
        }
        reject_secret_text(trimmed, "slot.model")?;
    }

    if let Some(ref profile_dir) = slot.profile_dir {
        let trimmed = profile_dir.trim();
        if trimmed.is_empty() {
            return Err(HxCoreError::Epistemic(
                "invalid slot profile_dir: must be non-empty if specified".to_string(),
            ));
        }
        reject_secret_text(trimmed, "slot.profile_dir")?;
    }

    Ok(())
}

/// Validates a [`RoutingRule`] against all D66/D67 rules.
pub fn validate_routing_rule(rule: &RoutingRule) -> Result<()> {
    validate_identifier(&rule.rule_id, "rule_id")?;

    if let Some(ref goal) = rule.goal {
        let g = goal.trim();
        if g.is_empty() || g.len() > 40 {
            return Err(HxCoreError::Epistemic(
                "invalid routing rule goal: must be non-empty and <= 40 chars".to_string(),
            ));
        }
        reject_secret_text(g, "routing_rule.goal")?;
    }

    if !VALID_ROUTING_QUESTION_KINDS.contains(&rule.question_kind.as_str()) {
        return Err(HxCoreError::Epistemic(format!(
            "invalid routing rule question_kind '{}': expected '*' or a valid question kind (D66)",
            rule.question_kind
        )));
    }

    if let Some(ref tag) = rule.tag {
        if tag.is_empty()
            || tag.len() > 64
            || !tag.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'.' | b'_' | b':' | b'-')
            })
        {
            return Err(HxCoreError::Epistemic(format!(
                "invalid routing rule tag '{tag}': expected [a-z0-9._:-]{{1,64}}"
            )));
        }
        reject_secret_text(tag, "routing_rule.tag")?;
    }

    let has_pref = rule.preferred_slot.is_some()
        || rule.preferred_family.is_some()
        || rule.preferred_model.is_some();
    if !has_pref {
        return Err(HxCoreError::Epistemic(
            "invalid routing rule: at least one of preferred_slot, preferred_family, or preferred_model must be set (D66)"
                .to_string(),
        ));
    }

    if let Some(ref pref_slot) = rule.preferred_slot {
        validate_identifier(pref_slot, "preferred_slot")?;
    }

    if let Some(ref pref_fam) = rule.preferred_family {
        if !VALID_FAMILIES.contains(&pref_fam.as_str()) {
            return Err(HxCoreError::Epistemic(format!(
                "invalid preferred_family '{pref_fam}': expected 'claude', 'gpt', or 'gemini' (D66)"
            )));
        }
    }

    if let Some(ref pref_model) = rule.preferred_model {
        let trimmed = pref_model.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(HxCoreError::Epistemic(
                "invalid preferred_model: must be non-empty and <= 120 chars".to_string(),
            ));
        }
        reject_secret_text(trimmed, "routing_rule.preferred_model")?;
    }

    if let Some(ref note) = rule.note {
        reject_secret_text(note, "routing_rule.note")?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Ledger persistence via `control.changed` & `state` table (zero schema change)
// ---------------------------------------------------------------------------

/// Returns the three default fallback slots (`claude:default`, `codex:default`, `agy:default`)
/// at `85.0%` share, `enabled = true`, `max_concurrent = 1`.
pub fn default_provider_slots() -> Vec<ProviderSlot> {
    let mut slots = vec![
        ProviderSlot::default_for_vendor("claude").expect("valid default claude slot"),
        ProviderSlot::default_for_vendor("codex").expect("valid default codex slot"),
        ProviderSlot::default_for_vendor("agy").expect("valid default agy slot"),
    ];
    slots.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
    slots
}

/// Inserts or updates a [`ProviderSlot`] in the ledger via `control.changed` (`slot:<slot_id>`).
/// Only `by == "owner"` is permitted (D65).
pub fn upsert_provider_slot(
    ledger: &mut Ledger,
    slot: &ProviderSlot,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may modify provider slots, got by='{by}' (D65)"
        )));
    }
    slot.validate()?;
    let key = format!("{SLOT_STATE_PREFIX}{}", slot.slot_id);
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": key,
            "removed": false,
            "slot_id": slot.slot_id,
            "vendor": slot.vendor,
            "family": slot.family,
            "model": slot.model,
            "profile_dir": slot.profile_dir,
            "share_pct": slot.share_pct,
            "enabled": slot.enabled,
            "max_concurrent": slot.max_concurrent,
            "slot": slot,
        }),
    )
}

/// Marks a configured [`ProviderSlot`] removed in the append-only ledger via `control.changed`.
/// Only `by == "owner"` is permitted (D65).
pub fn remove_provider_slot(ledger: &mut Ledger, slot_id: &str, by: &str) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may remove provider slots, got by='{by}' (D65)"
        )));
    }
    validate_identifier(slot_id, "slot_id")?;
    let key = format!("{SLOT_STATE_PREFIX}{slot_id}");
    let existing = ledger.get_state(&key)?;
    let is_active = existing
        .as_ref()
        .is_some_and(|v| v.get("removed").and_then(Value::as_bool) != Some(true));
    if !is_active {
        return Err(HxCoreError::NotFound(format!("provider slot '{slot_id}'")));
    }
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": key,
            "removed": true,
            "slot_id": slot_id,
        }),
    )
}

/// Updates `share_pct` (`0.0..=100.0`) on an existing slot (or materializes a default `<vendor>:default`
/// slot when adjusting it before any explicit slots are configured). Only `by == "owner"` is permitted.
pub fn set_slot_share_pct(
    ledger: &mut Ledger,
    slot_id: &str,
    share_pct: f64,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may change slot share_pct, got by='{by}' (D65)"
        )));
    }
    if !share_pct.is_finite() || !(0.0..=100.0).contains(&share_pct) {
        return Err(HxCoreError::Epistemic(format!(
            "invalid share_pct '{share_pct}': must be finite and within 0.0..=100.0 (D65)"
        )));
    }
    let mut slot = find_slot_for_mutation(ledger, slot_id)?;
    slot.share_pct = share_pct;
    upsert_provider_slot(ledger, &slot, by)
}

/// Enables or disables a slot (or materializes a default `<vendor>:default` slot).
/// Only `by == "owner"` is permitted.
pub fn set_slot_enabled(
    ledger: &mut Ledger,
    slot_id: &str,
    enabled: bool,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may enable/disable provider slots, got by='{by}' (D65)"
        )));
    }
    let mut slot = find_slot_for_mutation(ledger, slot_id)?;
    slot.enabled = enabled;
    upsert_provider_slot(ledger, &slot, by)
}

fn find_slot_for_mutation(ledger: &Ledger, slot_id: &str) -> Result<ProviderSlot> {
    validate_identifier(slot_id, "slot_id")?;
    let key = format!("{SLOT_STATE_PREFIX}{slot_id}");
    if let Some(val) = ledger.get_state(&key)? {
        if val.get("removed").and_then(Value::as_bool) != Some(true) {
            if let Some(slot_val) = val.get("slot") {
                let slot: ProviderSlot = serde_json::from_value(slot_val.clone())?;
                return Ok(slot);
            }
        }
    }
    // If no explicit slots are configured yet, allow mutating a default `<vendor>:default` slot.
    if list_configured_provider_slots(ledger)?.is_empty() {
        if let Some(default_slot) = default_provider_slots()
            .into_iter()
            .find(|s| s.slot_id == slot_id)
        {
            return Ok(default_slot);
        }
    }
    Err(HxCoreError::NotFound(format!("provider slot '{slot_id}'")))
}

/// Lists strictly the explicitly configured (non-removed) [`ProviderSlot`] entries stored in the ledger.
pub fn list_configured_provider_slots(ledger: &Ledger) -> Result<Vec<ProviderSlot>> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT value FROM state WHERE key LIKE 'slot:%' ORDER BY key ASC")?;
    let mut slots = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let raw: String = r.get(0)?;
        let val: Value = serde_json::from_str(&raw)?;
        if val.get("removed").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(slot_val) = val.get("slot") {
            let slot: ProviderSlot = serde_json::from_value(slot_val.clone())?;
            slots.push(slot);
        }
    }
    slots.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
    Ok(slots)
}

/// Lists provider slots: returns explicitly configured slots if any exist, otherwise falls back
/// cleanly to the default single slot per vendor (`agy:default`, `claude:default`, `codex:default`)
/// at `85.0%` share.
pub fn list_provider_slots(ledger: &Ledger) -> Result<Vec<ProviderSlot>> {
    list_effective_provider_slots(ledger)
}

/// Returns the effective provider slot pool used by the router and CLI: configured slots when
/// present, or the three default single-vendor slots (`*:default` at `85.0%`) when none are configured.
pub fn list_effective_provider_slots(ledger: &Ledger) -> Result<Vec<ProviderSlot>> {
    let configured = list_configured_provider_slots(ledger)?;
    if configured.is_empty() {
        Ok(default_provider_slots())
    } else {
        Ok(configured)
    }
}

/// Inserts or updates a [`RoutingRule`] in the ledger via `control.changed` (`routing_rule:<rule_id>`).
/// Only `by == "owner"` is permitted (D66, D67).
pub fn upsert_routing_rule(
    ledger: &mut Ledger,
    rule: &RoutingRule,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may modify routing rules, got by='{by}' (D66)"
        )));
    }
    rule.validate()?;
    let key = format!("{ROUTING_RULE_STATE_PREFIX}{}", rule.rule_id);
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": key,
            "removed": false,
            "rule_id": rule.rule_id,
            "goal": rule.goal,
            "question_kind": rule.question_kind,
            "tag": rule.tag,
            "preferred_slot": rule.preferred_slot,
            "preferred_family": rule.preferred_family,
            "preferred_model": rule.preferred_model,
            "fallback": rule.fallback.as_str(),
            "enabled": rule.enabled,
            "note": rule.note,
            "rule": rule,
        }),
    )
}

/// Marks a [`RoutingRule`] removed in the append-only ledger via `control.changed`.
/// Only `by == "owner"` is permitted (D66).
pub fn remove_routing_rule(ledger: &mut Ledger, rule_id: &str, by: &str) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may remove routing rules, got by='{by}' (D66)"
        )));
    }
    validate_identifier(rule_id, "rule_id")?;
    let key = format!("{ROUTING_RULE_STATE_PREFIX}{rule_id}");
    let existing = ledger.get_state(&key)?;
    let is_active = existing
        .as_ref()
        .is_some_and(|v| v.get("removed").and_then(Value::as_bool) != Some(true));
    if !is_active {
        return Err(HxCoreError::NotFound(format!("routing rule '{rule_id}'")));
    }
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": key,
            "removed": true,
            "rule_id": rule_id,
        }),
    )
}

/// Lists all active (non-removed) [`RoutingRule`] records stored in the ledger, sorted by `rule_id`.
pub fn list_routing_rules(ledger: &Ledger) -> Result<Vec<RoutingRule>> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT value FROM state WHERE key LIKE 'routing_rule:%' ORDER BY key ASC")?;
    let mut rules = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let raw: String = r.get(0)?;
        let val: Value = serde_json::from_str(&raw)?;
        if val.get("removed").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(rule_val) = val.get("rule") {
            let rule: RoutingRule = serde_json::from_value(rule_val.clone())?;
            rules.push(rule);
        }
    }
    rules.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));
    Ok(rules)
}

/// Persists [`FleetResourceConfig`] in the ledger via `control.changed` (`fleet:config`).
/// Only `by == "owner"` is permitted (D66).
pub fn set_fleet_config(
    ledger: &mut Ledger,
    config: &FleetResourceConfig,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may modify fleet config, got by='{by}' (D66)"
        )));
    }
    config.validate()?;
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": FLEET_CONFIG_STATE_KEY,
            "max_total_legs": config.max_total_legs,
            "auto_balance": config.auto_balance,
            "config": config,
        }),
    )
}

/// Loads [`FleetResourceConfig`] from the ledger, falling back to [`FleetResourceConfig::default`]
/// if none has been recorded yet.
pub fn load_fleet_config(ledger: &Ledger) -> Result<FleetResourceConfig> {
    let Some(val) = ledger.get_state(FLEET_CONFIG_STATE_KEY)? else {
        return Ok(FleetResourceConfig::default());
    };
    if let Some(cfg_val) = val.get("config") {
        let cfg: FleetResourceConfig = serde_json::from_value(cfg_val.clone())?;
        return Ok(cfg);
    }
    Ok(FleetResourceConfig::default())
}

// ---------------------------------------------------------------------------
// Per-slot attestation helpers (D65 fail-closed)
// ---------------------------------------------------------------------------

fn read_slot_attestation_raw(
    ledger: &Ledger,
    provider_or_slot: &str,
    subject: &str,
) -> Result<(Option<String>, Option<String>)> {
    let key = format!("attest:{provider_or_slot}:{subject}");
    let row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT value, since FROM state WHERE key = ?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((raw_json, since)) = row else {
        return Ok((None, None));
    };
    let val: Value = serde_json::from_str(&raw_json)?;
    let attested = val
        .get("value")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    Ok((attested, Some(since)))
}

/// Returns `true` iff `overflow = off` is attested for `slot` (D30, D65).
///
/// - Checks per-slot `attest:<slot_id>:overflow` first.
/// - For implicit default slots (`<vendor>:default`), falls back to `attest:<vendor>:overflow`
///   for M0–M6 backward compatibility.
/// - For explicit named slots (e.g. `claude:2`), fails closed unless per-slot attestation exists.
pub fn slot_overflow_attested_off(ledger: &Ledger, slot: &ProviderSlot) -> Result<bool> {
    let (slot_val, _) = read_slot_attestation_raw(ledger, &slot.slot_id, "overflow")?;
    if let Some(v) = slot_val {
        return Ok(v == "off");
    }
    if slot.is_default_slot() {
        let (vendor_val, _) = read_slot_attestation_raw(ledger, &slot.vendor, "overflow")?;
        return Ok(vendor_val.as_deref() == Some("off"));
    }
    Ok(false)
}

/// Computes effective privacy clearance for `slot` from dated `attest.recorded` events (D36, D65).
///
/// - Checks per-slot `attest:<slot_id>:training_switch` and `attest:<slot_id>:clearance` first.
/// - For implicit default slots (`<vendor>:default`), falls back to [`compute_vendor_clearance`]
///   when per-slot attestations are absent.
/// - For explicit named slots, fails closed to [`PrivacyClass::Open`] until per-slot attestations
///   are recorded.
pub fn compute_slot_clearance(ledger: &Ledger, slot: &ProviderSlot) -> Result<VendorClearance> {
    let (ts_val, ts_at) = read_slot_attestation_raw(ledger, &slot.slot_id, "training_switch")?;
    let (cl_val, cl_at) = read_slot_attestation_raw(ledger, &slot.slot_id, "clearance")?;

    if ts_val.is_none() && cl_val.is_none() && slot.is_default_slot() {
        return compute_vendor_clearance(ledger, &slot.vendor);
    }

    let training_switch_off = ts_val.as_deref() == Some("off");
    let (clearance, reason) = if !training_switch_off {
        (
            PrivacyClass::Open,
            format!(
                "open only: slot '{}' missing dated training_switch=off attestation (D36, D65)",
                slot.slot_id
            ),
        )
    } else {
        match cl_val.as_deref() {
            Some("private") => (
                PrivacyClass::Private,
                format!(
                    "slot '{}' cleared for private (training_switch=off at {}, clearance=private at {})",
                    slot.slot_id,
                    ts_at.as_deref().unwrap_or("unknown"),
                    cl_at.as_deref().unwrap_or("unknown")
                ),
            ),
            Some("sealed") => (
                PrivacyClass::Sealed,
                format!(
                    "slot '{}' cleared for private+own-sealed (training_switch=off at {}, clearance=sealed at {})",
                    slot.slot_id,
                    ts_at.as_deref().unwrap_or("unknown"),
                    cl_at.as_deref().unwrap_or("unknown")
                ),
            ),
            Some("open") => (
                PrivacyClass::Open,
                format!("open only: slot '{}' clearance explicitly attested as 'open'", slot.slot_id),
            ),
            _ => (
                PrivacyClass::Open,
                format!(
                    "open only: slot '{}' missing dated clearance=private attestation (D36, D65)",
                    slot.slot_id
                ),
            ),
        }
    };

    Ok(VendorClearance {
        provider: slot.slot_id.clone(),
        family: slot.family.clone(),
        clearance,
        training_switch_off,
        training_switch_attested_at: ts_at,
        clearance_attested_value: cl_val,
        clearance_attested_at: cl_at,
        web_search_disabled_required: clearance >= PrivacyClass::Private,
        reason,
    })
}

// ---------------------------------------------------------------------------
// Pure deterministic usage-driven smart router (D66)
// ---------------------------------------------------------------------------

/// Runtime quota, attestation, clearance, and concurrency snapshot for one [`ProviderSlot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotRuntimeState {
    pub slot: ProviderSlot,
    pub attested_overflow_off: bool,
    pub clearance: PrivacyClass,
    pub used_fraction: f64,
    #[serde(default)]
    pub seconds_until_reset: Option<i64>,
    #[serde(default)]
    pub window_duration_secs: Option<i64>,
    pub active_legs: u32,
    pub throttled_or_closed: bool,
    #[serde(default)]
    pub yield_weight: Option<f64>,
}

/// Task routing input describing privacy requirements, task kind, and D62 unsteered status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTaskRequest {
    #[serde(default)]
    pub goal: Option<String>,
    pub question_kind: String,
    #[serde(default)]
    pub tag: Option<String>,
    pub required_class: PrivacyClass,
    #[serde(default)]
    pub sealed_to: Option<String>,
    pub unsteered: bool,
    #[serde(default)]
    pub excluded_families: Vec<String>,
}

/// How [`select_slot_for_task`] arrived at its decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteDecisionMode {
    /// Selected a slot matching the highest-specificity [`RoutingRule`].
    ExplicitRule,
    /// Selected via usage-driven headroom + expiring-window urgency scoring.
    UsageAutoBalance,
    /// A matching [`RoutingRule`] with `fallback = wait` had no currently eligible matching slot.
    WaitingForPreferred,
    /// No slot passed hard constraints.
    NoEligibleSlot,
}

/// Per-slot eligibility and score breakdown returned inside [`RouteDecision`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotScoreBreakdown {
    pub slot_id: String,
    pub vendor: String,
    pub family: String,
    pub model: Option<String>,
    pub eligible: bool,
    pub rejection_reason: Option<String>,
    pub remaining_share_ratio: f64,
    pub reset_urgency_boost: f64,
    pub yield_multiplier: f64,
    pub total_score: f64,
    pub matches_rule: bool,
}

/// Deterministic routing output from [`select_slot_for_task`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub selected_slot: Option<String>,
    pub selected_family: Option<String>,
    pub selected_model: Option<String>,
    pub matched_rule_id: Option<String>,
    pub mode: RouteDecisionMode,
    pub reason: String,
    pub candidates: Vec<SlotScoreBreakdown>,
}

fn check_hard_constraints(
    req: &RouteTaskRequest,
    state: &SlotRuntimeState,
) -> Option<&'static str> {
    if !state.slot.enabled {
        return Some("disabled");
    }
    if !state.slot.share_pct.is_finite() || state.slot.share_pct <= 0.0 {
        return Some("share_zero");
    }
    if !state.attested_overflow_off {
        return Some("overflow_not_attested_off");
    }
    // Mirror `VendorClearance::allows_record`: private clearance allows own-family sealed records;
    // open-only clearance allows only Open records; Sealed with missing sealed_to fails closed.
    let effective_clearance = if state.clearance >= PrivacyClass::Private {
        PrivacyClass::Sealed
    } else {
        PrivacyClass::Open
    };
    if !req.required_class.is_visible_to(
        effective_clearance,
        &state.slot.family,
        req.sealed_to.as_deref(),
    ) {
        return Some("clearance");
    }
    if state.throttled_or_closed {
        return Some("throttled_or_closed");
    }
    if state.slot.max_concurrent == 0 || state.active_legs >= state.slot.max_concurrent {
        return Some("concurrency_limit");
    }
    if req
        .excluded_families
        .iter()
        .any(|f| f == &state.slot.family)
    {
        return Some("excluded_family");
    }
    if !state.used_fraction.is_finite() || state.used_fraction < 0.0 {
        return Some("quota_unknown");
    }
    let share_cap = state.slot.share_fraction();
    if state.used_fraction >= share_cap {
        return Some("share_exhausted");
    }
    None
}

fn score_eligible_slot(state: &SlotRuntimeState) -> (f64, f64, f64, f64) {
    let share_cap = state.slot.share_fraction();
    let remaining_share_ratio = if share_cap > 0.0 {
        ((share_cap - state.used_fraction) / share_cap).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let reset_urgency_boost = match state.seconds_until_reset {
        Some(secs_left) => {
            let dur = state
                .window_duration_secs
                .filter(|&d| d > 0)
                .unwrap_or(DEFAULT_WINDOW_DURATION_SECS);
            let frac_left = (secs_left.max(0) as f64 / dur as f64).clamp(0.0, 1.0);
            MAX_RESET_URGENCY_BOOST * (1.0 - frac_left)
        }
        None => 0.0,
    };

    let yield_multiplier = match state.yield_weight {
        Some(w) if w.is_finite() && w > 0.0 => w.clamp(0.5, 2.0),
        _ => 1.0,
    };

    let total_score = remaining_share_ratio * (1.0 + reset_urgency_boost) * yield_multiplier;
    (
        remaining_share_ratio,
        reset_urgency_boost,
        yield_multiplier,
        total_score,
    )
}

fn cmp_breakdown_rank(a: &SlotScoreBreakdown, b: &SlotScoreBreakdown) -> Ordering {
    match (a.eligible, b.eligible) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.slot_id.cmp(&b.slot_id),
        (true, true) => {
            if (a.total_score - b.total_score).abs() <= 1e-12 {
                a.slot_id.cmp(&b.slot_id)
            } else {
                b.total_score.total_cmp(&a.total_score)
            }
        }
    }
}

/// Pure, deterministic usage-driven slot router (`docs/spec/13-account-pools-and-routing.md`, D66).
///
/// 1. Filters every slot by non-negotiable hard constraints (enabled, `share_pct > 0`,
///    `attested_overflow_off`, privacy clearance & `sealed_to`, not `throttled_or_closed`,
///    `active_legs < max_concurrent`, not in `excluded_families`, and `used_fraction < share_pct/100`).
/// 2. If `!req.unsteered` (honoring D62 unsteered-lane exemption!), finds the highest-specificity
///    enabled [`RoutingRule`] (`goal+kind+tag > goal+kind > kind+tag > kind`, tie-broken by `rule_id`).
///    - If an eligible slot satisfies the rule, picks the highest-scoring matching slot (`ExplicitRule`).
///    - If no eligible slot matches and `rule.fallback == Wait`, returns `WaitingForPreferred`.
///    - If `rule.fallback == Auto`, falls through to usage-driven auto-balance.
/// 3. Usage-driven auto-balance (`UsageAutoBalance`): picks the highest-scoring eligible slot by
///    `remaining_share_ratio * (1 + reset_urgency_boost) * yield_multiplier`, tie-broken by `slot_id`.
pub fn select_slot_for_task(
    req: &RouteTaskRequest,
    slots: &[SlotRuntimeState],
    rules: &[RoutingRule],
) -> RouteDecision {
    // 1. Evaluate hard constraints & compute deterministic scores for every slot.
    let mut breakdowns: Vec<SlotScoreBreakdown> = slots
        .iter()
        .map(|st| {
            if let Some(reason) = check_hard_constraints(req, st) {
                SlotScoreBreakdown {
                    slot_id: st.slot.slot_id.clone(),
                    vendor: st.slot.vendor.clone(),
                    family: st.slot.family.clone(),
                    model: st.slot.model.clone(),
                    eligible: false,
                    rejection_reason: Some(reason.to_string()),
                    remaining_share_ratio: 0.0,
                    reset_urgency_boost: 0.0,
                    yield_multiplier: 1.0,
                    total_score: 0.0,
                    matches_rule: false,
                }
            } else {
                let (rem, urg, yld, total) = score_eligible_slot(st);
                SlotScoreBreakdown {
                    slot_id: st.slot.slot_id.clone(),
                    vendor: st.slot.vendor.clone(),
                    family: st.slot.family.clone(),
                    model: st.slot.model.clone(),
                    eligible: true,
                    rejection_reason: None,
                    remaining_share_ratio: rem,
                    reset_urgency_boost: urg,
                    yield_multiplier: yld,
                    total_score: total,
                    matches_rule: false,
                }
            }
        })
        .collect();

    // 2. Find best matching enabled RoutingRule when `!req.unsteered` (D62 exemption!).
    let matched_rule: Option<&RoutingRule> = if req.unsteered {
        None
    } else {
        rules
            .iter()
            .filter(|r| r.matches_request(req))
            .min_by(|a, b| {
                b.specificity()
                    .cmp(&a.specificity())
                    .then_with(|| a.rule_id.cmp(&b.rule_id))
            })
    };

    if let Some(rule) = matched_rule {
        for (bd, st) in breakdowns.iter_mut().zip(slots.iter()) {
            bd.matches_rule = rule.matches_slot(&st.slot);
        }
    }

    // Sort deterministically: eligible descending by score then slot_id, then rejected by slot_id.
    breakdowns.sort_by(cmp_breakdown_rank);

    // 3. Apply explicit rule if present.
    if let Some(rule) = matched_rule {
        if let Some(best_matching) = breakdowns.iter().find(|b| b.eligible && b.matches_rule) {
            return RouteDecision {
                selected_slot: Some(best_matching.slot_id.clone()),
                selected_family: Some(best_matching.family.clone()),
                selected_model: best_matching.model.clone(),
                matched_rule_id: Some(rule.rule_id.clone()),
                mode: RouteDecisionMode::ExplicitRule,
                reason: format!(
                    "matched routing rule '{}' (specificity {}, score {:.4})",
                    rule.rule_id,
                    rule.specificity(),
                    best_matching.total_score
                ),
                candidates: breakdowns,
            };
        }

        if rule.fallback == RouteFallback::Wait {
            return RouteDecision {
                selected_slot: None,
                selected_family: None,
                selected_model: None,
                matched_rule_id: Some(rule.rule_id.clone()),
                mode: RouteDecisionMode::WaitingForPreferred,
                reason: format!(
                    "waiting for preferred slot/family/model under routing rule '{}' (fallback=wait)",
                    rule.rule_id
                ),
                candidates: breakdowns,
            };
        }
    }

    // 4. Usage-driven auto-balance across all eligible slots.
    if let Some(best) = breakdowns.iter().find(|b| b.eligible) {
        let reason = if req.unsteered {
            format!(
                "unsteered lane (D62) usage auto-balance selected '{}' (headroom {:.1}%, urgency +{:.1}%, score {:.4})",
                best.slot_id,
                best.remaining_share_ratio * 100.0,
                best.reset_urgency_boost * 100.0,
                best.total_score
            )
        } else if let Some(rule) = matched_rule {
            format!(
                "rule '{}' had no eligible match (fallback=auto); usage auto-balance selected '{}' (headroom {:.1}%, score {:.4})",
                rule.rule_id,
                best.slot_id,
                best.remaining_share_ratio * 100.0,
                best.total_score
            )
        } else {
            format!(
                "usage auto-balance selected '{}' (headroom {:.1}%, urgency +{:.1}%, score {:.4})",
                best.slot_id,
                best.remaining_share_ratio * 100.0,
                best.reset_urgency_boost * 100.0,
                best.total_score
            )
        };
        return RouteDecision {
            selected_slot: Some(best.slot_id.clone()),
            selected_family: Some(best.family.clone()),
            selected_model: best.model.clone(),
            matched_rule_id: matched_rule.map(|r| r.rule_id.clone()),
            mode: RouteDecisionMode::UsageAutoBalance,
            reason,
            candidates: breakdowns,
        };
    }

    RouteDecision {
        selected_slot: None,
        selected_family: None,
        selected_model: None,
        matched_rule_id: matched_rule.map(|r| r.rule_id.clone()),
        mode: RouteDecisionMode::NoEligibleSlot,
        reason: "no provider slot passed hard constraints".to_string(),
        candidates: breakdowns,
    }
}
