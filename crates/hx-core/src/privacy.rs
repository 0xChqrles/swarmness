//! Privacy classes, vendor clearances, single deterministic dispatch gate,
//! `hx class` transitions, embargo helpers, and M2-T03a random-schedule verifier
//! (`docs/spec/08-privacy-and-release.md` §1–§4, `docs/spec/05-work-lifecycle.md` §7.1,
//! `docs/spec/09-owner-controls.md`, M2-05, M2-07, M2-T03, D26, D29, D35, D36).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::brief::BoardEntry;
use crate::error::{HxCoreError, Result};
use crate::ledger::Ledger;

/// Three-tier privacy class ordering: `Open < Private < Sealed`
/// (`docs/spec/08-privacy-and-release.md` §1).
///
/// Kept as a Copy unit-variant enum for SQLite and workspace compatibility;
/// pair with `sealed_to: Option<&str>` or use [`RecordClass`] when carrying
/// the owning family of a `Sealed` record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrivacyClass {
    Open = 0,
    Private = 1,
    Sealed = 2,
}

impl PrivacyClass {
    /// Parses `"open"`, `"private"`, or `"sealed"`.
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "open" => Ok(Self::Open),
            "private" => Ok(Self::Private),
            "sealed" => Ok(Self::Sealed),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid privacy class '{other}'"
            ))),
        }
    }

    /// Parses an optional class string; missing class defaults to `Private`
    /// (`08-privacy-and-release.md` §1 rule 7).
    pub fn parse_or_default(opt: Option<&str>) -> Result<Self> {
        match opt.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => Self::parse(s),
            None => Ok(Self::Private),
        }
    }

    /// Canonical lowercase string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Private => "private",
            Self::Sealed => "sealed",
        }
    }

    /// Returns the stricter of two classes.
    pub fn strictest(self, other: Self) -> Self {
        if self >= other {
            self
        } else {
            other
        }
    }

    /// Returns `true` if a record of class `self` (with optional `sealed_to`) is visible
    /// to a leg of `family` whose vendor has `vendor_clearance`.
    pub fn is_visible_to(
        self,
        vendor_clearance: PrivacyClass,
        family: &str,
        sealed_to: Option<&str>,
    ) -> bool {
        if self > vendor_clearance {
            return false;
        }
        match self {
            Self::Open | Self::Private => true,
            Self::Sealed => sealed_to == Some(family),
        }
    }
}

/// Full privacy class label carrying the owning family for `Sealed(family)`
/// (`08-privacy-and-release.md` §1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordClass {
    Open,
    Private,
    Sealed(String),
}

impl RecordClass {
    /// Constructs a [`RecordClass`] from optional `(class, sealed_to)` fields.
    /// Per rule 7, a missing class is treated as `Private`.
    pub fn from_parts(class: Option<&str>, sealed_to: Option<&str>) -> Result<Self> {
        let level = PrivacyClass::parse_or_default(class)?;
        match level {
            PrivacyClass::Open => Ok(Self::Open),
            PrivacyClass::Private => Ok(Self::Private),
            PrivacyClass::Sealed => {
                let family = sealed_to
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HxCoreError::Epistemic(
                            "sealed record requires a non-empty sealed_to family".to_string(),
                        )
                    })?;
                Ok(Self::Sealed(family.to_string()))
            }
        }
    }

    /// Returns the tier level (`Open`, `Private`, or `Sealed`).
    pub fn level(&self) -> PrivacyClass {
        match self {
            Self::Open => PrivacyClass::Open,
            Self::Private => PrivacyClass::Private,
            Self::Sealed(_) => PrivacyClass::Sealed,
        }
    }

    /// Returns the owning family if `Sealed`, else `None`.
    pub fn sealed_to(&self) -> Option<&str> {
        match self {
            Self::Sealed(f) => Some(f.as_str()),
            Self::Open | Self::Private => None,
        }
    }

    /// Returns `true` if visible to `family` under `vendor_clearance`.
    pub fn is_visible_to(&self, vendor_clearance: PrivacyClass, family: &str) -> bool {
        self.level()
            .is_visible_to(vendor_clearance, family, self.sealed_to())
    }

    /// Combines two source classes under rule 1 ("Anything derived takes the strictest
    /// class of its sources"). Refuses combining records sealed to two different families
    /// because no family is permitted to see both.
    pub fn strictest(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Sealed(a), Self::Sealed(b)) if a != b => Err(HxCoreError::Epistemic(format!(
                "class: cannot combine sources sealed to different families ('{a}' and '{b}')"
            ))),
            (Self::Sealed(f), _) | (_, Self::Sealed(f)) => Ok(Self::Sealed(f.clone())),
            (Self::Private, _) | (_, Self::Private) => Ok(Self::Private),
            (Self::Open, Self::Open) => Ok(Self::Open),
        }
    }
}

/// Returns the strictest [`PrivacyClass`] across all sources (`08-privacy-and-release.md` §1 rule 1).
/// Returns `PrivacyClass::Open` for an empty source list.
pub fn strictest_class<I>(classes: I) -> PrivacyClass
where
    I: IntoIterator<Item = PrivacyClass>,
{
    classes
        .into_iter()
        .fold(PrivacyClass::Open, PrivacyClass::strictest)
}

/// Returns the strictest [`RecordClass`] across all sources, preserving `Sealed(family)`
/// and rejecting conflicting `Sealed(f1)` + `Sealed(f2)` sources (`08-privacy-and-release.md` §1).
pub fn strictest_record_class<I>(classes: I) -> Result<RecordClass>
where
    I: IntoIterator<Item = RecordClass>,
{
    let mut acc = RecordClass::Open;
    for cls in classes {
        acc = acc.strictest(&cls)?;
    }
    Ok(acc)
}

/// Maps a provider identifier (`claude`, `codex`, `agy`) to its canonical model family.
pub fn family_for_provider(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("claude"),
        "codex" => Some("gpt"),
        "agy" => Some("gemini"),
        _ => None,
    }
}

/// Maps a model family (`claude`, `gpt`, `gemini`) to its canonical provider identifier.
pub fn provider_for_family(family: &str) -> Option<&'static str> {
    match family {
        "claude" => Some("claude"),
        "gpt" => Some("codex"),
        "gemini" => Some("agy"),
        _ => None,
    }
}

/// Effective vendor clearance computed from dated `attest.recorded` events in the ledger
/// (`docs/spec/08-privacy-and-release.md` §2, `docs/spec/09-owner-controls.md`, D36).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorClearance {
    pub provider: String,
    pub family: String,
    pub clearance: PrivacyClass,
    pub training_switch_off: bool,
    pub training_switch_attested_at: Option<String>,
    pub clearance_attested_value: Option<String>,
    pub clearance_attested_at: Option<String>,
    /// True whenever the vendor may receive `Private` (or `Sealed`) work:
    /// web search MUST be switched off on private legs (`08-privacy-and-release.md` §4, D-13).
    pub web_search_disabled_required: bool,
    pub reason: String,
}

impl VendorClearance {
    /// Returns `true` if this vendor may receive a record of `record_class`.
    /// Per `08-privacy-and-release.md` §3, a vendor cleared for `private` may also see
    /// records `sealed_to` its own family, while an `open`-only vendor sees NO `sealed`
    /// records (not even those sealed to its own family).
    pub fn allows_record(&self, record_class: &RecordClass) -> bool {
        record_class.is_visible_to(self.effective_clearance_with_own_sealed(), &self.family)
    }

    /// Returns the effective clearance level for `self` on records sealed to `self.family`
    /// (`08-privacy-and-release.md` §3: a vendor cleared for `private` may see records
    /// `sealed_to` its own family; an `open`-only vendor sees NO `sealed` records).
    pub fn effective_clearance_with_own_sealed(&self) -> PrivacyClass {
        if self.clearance >= PrivacyClass::Private {
            PrivacyClass::Sealed
        } else {
            PrivacyClass::Open
        }
    }
}

/// Computes a vendor's [`VendorClearance`] strictly from dated `attest.recorded` events
/// stored in the ledger (`08-privacy-and-release.md` §2, D36).
///
/// Rules:
/// - Both `training_switch = "off"` AND `clearance = "private"` (or `"sealed"`) attestations
///   are required for `PrivacyClass::Private` (or `Sealed`).
/// - Missing either attestation closes the vendor for `Private` (falls back to `Open` only).
/// - Google (`agy` / `gemini`) defaults to `Open` only per D36 unless the owner explicitly
///   attests both `training_switch = "off"` and `clearance = "private"`.
pub fn compute_vendor_clearance(ledger: &Ledger, provider: &str) -> Result<VendorClearance> {
    let family = family_for_provider(provider)
        .ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "unknown provider '{provider}': expected 'claude', 'codex', or 'agy'"
            ))
        })?
        .to_string();

    let (ts_val, ts_at) = read_attestation(ledger, provider, "training_switch")?;
    let (cl_val, cl_at) = read_attestation(ledger, provider, "clearance")?;

    let training_switch_off = ts_val.as_deref() == Some("off");
    let (clearance, reason) = if !training_switch_off {
        let r = if provider == "agy" {
            "open only: Google defaults to open (D36) and training_switch=off is not attested"
                .to_string()
        } else if ts_val.is_none() {
            "open only: missing dated training_switch=off attestation".to_string()
        } else {
            format!(
                "open only: training_switch is attested as '{}', not 'off'",
                ts_val.as_deref().unwrap_or("")
            )
        };
        (PrivacyClass::Open, r)
    } else {
        match cl_val.as_deref() {
            Some("private") => (
                PrivacyClass::Private,
                format!(
                    "cleared for private (training_switch=off at {}, clearance=private at {})",
                    ts_at.as_deref().unwrap_or("unknown"),
                    cl_at.as_deref().unwrap_or("unknown")
                ),
            ),
            Some("sealed") => (
                PrivacyClass::Sealed,
                format!(
                    "cleared for private+own-sealed (training_switch=off at {}, clearance=sealed at {})",
                    ts_at.as_deref().unwrap_or("unknown"),
                    cl_at.as_deref().unwrap_or("unknown")
                ),
            ),
            Some("open") => (
                PrivacyClass::Open,
                "open only: clearance explicitly attested as 'open'".to_string(),
            ),
            None => {
                let r = if provider == "agy" {
                    "open only: Google defaults to open without clearance=private attestation (D36)"
                        .to_string()
                } else {
                    "open only: missing dated clearance=private attestation".to_string()
                };
                (PrivacyClass::Open, r)
            }
            Some(other) => (
                PrivacyClass::Open,
                format!("open only: unrecognised clearance attestation '{other}'"),
            ),
        }
    };

    Ok(VendorClearance {
        provider: provider.to_string(),
        family,
        clearance,
        training_switch_off,
        training_switch_attested_at: ts_at,
        clearance_attested_value: cl_val,
        clearance_attested_at: cl_at,
        web_search_disabled_required: clearance >= PrivacyClass::Private,
        reason,
    })
}

/// Computes [`VendorClearance`] for all three configured providers (`claude`, `codex`, `agy`).
pub fn compute_all_vendor_clearances(ledger: &Ledger) -> Result<Vec<VendorClearance>> {
    let mut out = Vec::with_capacity(3);
    for provider in ["claude", "codex", "agy"] {
        out.push(compute_vendor_clearance(ledger, provider)?);
    }
    Ok(out)
}

fn read_attestation(
    ledger: &Ledger,
    provider: &str,
    subject: &str,
) -> Result<(Option<String>, Option<String>)> {
    let key = format!("attest:{provider}:{subject}");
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

// ---------------------------------------------------------------------------
// Record class lookup & derived class inheritance
// ---------------------------------------------------------------------------

/// The owner chooses the id of a goal, so it need not look like `g1`.
fn class_of_goal(ledger: &Ledger, goal: &str) -> Result<RecordClass> {
    let class: Option<String> = ledger
        .connection()
        .query_row("SELECT class FROM goal WHERE id = ?1", [goal], |r| r.get(0))
        .optional()?;
    let class = class.ok_or_else(|| HxCoreError::NotFound(format!("goal '{goal}'")))?;
    RecordClass::from_parts(Some(&class), None)
}

/// Looks up the effective [`RecordClass`] of any record in `ledger` by its prefixed id.
///
/// - `t*`, `j*`, `s*`, `v*`, `x*`: our measurements, always at least `Private` (D35).
/// - `u*`: `public_item`, always `Open`.
/// - `q*`, `c*`, `p*`, `b*`: read from SQLite (missing class defaults to `Private` per §1 rule 7).
/// - `l*`: inherits the class of its question (§1 rule 4).
pub fn effective_class_of_record(ledger: &Ledger, record_id: &str) -> Result<RecordClass> {
    let Some((prefix, _)) = split_record_id(record_id) else {
        return Err(HxCoreError::NotFound(format!("record '{record_id}'")));
    };
    let conn = ledger.connection();
    match prefix {
        "q" => {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT class, sealed_to FROM question WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (cls, sealed_to) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("question '{record_id}'")))?;
            RecordClass::from_parts(Some(&cls), sealed_to.as_deref())
        }
        "c" => {
            let row: Option<(String, Option<String>, String)> = conn
                .query_row(
                    "SELECT class, sealed_to, origin FROM claim WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (cls, sealed_to, origin) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("claim '{record_id}'")))?;
            let rc = RecordClass::from_parts(Some(&cls), sealed_to.as_deref())?;
            // D35: every measurement we make is at least `private`.
            if origin == "measured" && rc == RecordClass::Open {
                return Err(HxCoreError::Epistemic(format!(
                    "class: D35 violation: measured claim '{record_id}' cannot be 'open'"
                )));
            }
            Ok(rc)
        }
        "p" => {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT class, sealed_to FROM piece WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (cls, sealed_to) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("piece '{record_id}'")))?;
            RecordClass::from_parts(Some(&cls), sealed_to.as_deref())
        }
        "b" => {
            let cls: Option<String> = conn
                .query_row("SELECT class FROM base WHERE id = ?1", [record_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let cls = cls.ok_or_else(|| HxCoreError::NotFound(format!("base '{record_id}'")))?;
            RecordClass::from_parts(Some(&cls), None)
        }
        "l" => {
            let q_id: Option<String> = conn
                .query_row("SELECT question FROM leg WHERE id = ?1", [record_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let q_id = q_id.ok_or_else(|| HxCoreError::NotFound(format!("leg '{record_id}'")))?;
            effective_class_of_record(ledger, &q_id)
        }
        "u" => {
            let exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM public_item WHERE id = ?1)",
                [record_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(HxCoreError::NotFound(format!("public_item '{record_id}'")));
            }
            Ok(RecordClass::Open)
        }
        "t" | "j" | "s" | "v" | "x" => {
            let table = match prefix {
                "t" => "trial",
                "j" => "job",
                "s" => "series",
                "v" => "verdict",
                "x" => "calibration",
                _ => unreachable!(),
            };
            let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)");
            let exists: i64 = conn.query_row(&sql, [record_id], |r| r.get(0))?;
            if exists == 0 {
                return Err(HxCoreError::NotFound(format!("{table} '{record_id}'")));
            }
            // If tied to a sealed question, inherit its sealed class; otherwise at least Private (D35).
            if let Some(q_id) = measurement_question_id(conn, prefix, record_id)? {
                let q_cls = effective_class_of_record(ledger, &q_id)?;
                q_cls.strictest(&RecordClass::Private)
            } else {
                Ok(RecordClass::Private)
            }
        }
        "g" => class_of_goal(ledger, record_id),
        "m" => {
            let gid: Option<String> = conn
                .query_row("SELECT goal FROM plan WHERE id = ?1", [record_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let gid = gid.ok_or_else(|| HxCoreError::NotFound(format!("plan '{record_id}'")))?;
            class_of_goal(ledger, &gid)
        }
        "k" => {
            let gid: Option<String> = conn
                .query_row("SELECT goal FROM judge WHERE id = ?1", [record_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let gid = gid.ok_or_else(|| HxCoreError::NotFound(format!("judge '{record_id}'")))?;
            class_of_goal(ledger, &gid)
        }
        "z" => {
            let kid: Option<String> = conn
                .query_row(
                    "SELECT judge FROM exploit WHERE id = ?1",
                    [record_id],
                    |r| r.get(0),
                )
                .optional()?;
            let kid = kid.ok_or_else(|| HxCoreError::NotFound(format!("exploit '{record_id}'")))?;
            effective_class_of_record(ledger, &kid)
        }
        "a" => {
            let gid: Option<String> = conn
                .query_row("SELECT goal FROM action WHERE id = ?1", [record_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let gid = gid.ok_or_else(|| HxCoreError::NotFound(format!("action '{record_id}'")))?;
            if gid.is_empty() {
                Ok(RecordClass::Private)
            } else {
                class_of_goal(ledger, &gid)
            }
        }
        "n" | "o" => {
            let table = if prefix == "n" {
                "anchor_set"
            } else {
                "observation"
            };
            let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)");
            let exists: i64 = conn.query_row(&sql, [record_id], |r| r.get(0))?;
            if exists == 0 {
                return Err(HxCoreError::NotFound(format!("{table} '{record_id}'")));
            }
            Ok(RecordClass::Private)
        }
        _ => Err(HxCoreError::NotFound(format!("record '{record_id}'"))),
    }
}

/// Computes the strictest [`RecordClass`] inherited by a record derived from `source_ids`
/// and optional `base_class` (`08-privacy-and-release.md` §1 rule 1).
pub fn compute_derived_class(
    ledger: &Ledger,
    source_ids: &[String],
    base_class: Option<RecordClass>,
) -> Result<RecordClass> {
    let mut classes = Vec::with_capacity(source_ids.len() + 1);
    if let Some(bc) = base_class {
        classes.push(bc);
    }
    for src in source_ids {
        classes.push(effective_class_of_record(ledger, src)?);
    }
    strictest_record_class(classes)
}

fn measurement_question_id(
    conn: &rusqlite::Connection,
    prefix: &str,
    record_id: &str,
) -> Result<Option<String>> {
    let q_id: Option<String> = match prefix {
        "s" => conn
            .query_row(
                "SELECT question FROM series WHERE id = ?1",
                [record_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
        "j" => conn
            .query_row(
                "SELECT s.question FROM job j JOIN series s ON j.series = s.id WHERE j.id = ?1",
                [record_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
        "t" => conn
            .query_row(
                "SELECT s.question FROM trial t \
                 JOIN job j ON t.job = j.id \
                 JOIN series s ON j.series = s.id \
                 WHERE t.id = ?1",
                [record_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
        "v" => conn
            .query_row(
                "SELECT s.question FROM verdict v JOIN series s ON v.series = s.id WHERE v.id = ?1",
                [record_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
        _ => None,
    };
    Ok(q_id)
}

// ---------------------------------------------------------------------------
// Embargo helpers (M2-07 / M2-T03b / D26)
// ---------------------------------------------------------------------------

/// Returns `true` if `claim_id` is visible to a leg of `(family, vendor_clearance)`
/// (`05-work-lifecycle.md` §7.1, `08-privacy-and-release.md` §3–§4, M2-T03b).
///
/// Enforces:
/// - Withdrawn claims are never visible.
/// - Embargoed claims (`embargo IS NOT NULL`) are hidden from other legs (and from briefs
///   when `viewing_leg_id` is `None`) until the series has a verdict or the question closes.
/// - D35: `measured` claims are never visible to `Open`-only clearance and cannot be `open`.
/// - Privacy class and `sealed_to` family isolation.
pub fn is_claim_visible_to_leg(
    ledger: &Ledger,
    claim_id: &str,
    viewing_leg_id: Option<&str>,
    family: &str,
    vendor_clearance: PrivacyClass,
) -> Result<bool> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        Option<String>,
        String,
        Option<String>,
        i64,
        Option<String>,
    )> = ledger
        .connection()
        .query_row(
            "SELECT class, sealed_to, origin, embargo, withdrawn, leg FROM claim WHERE id = ?1",
            [claim_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;

    let Some((cls_s, sealed_to, origin, embargo, withdrawn, _author_leg)) = row else {
        return Ok(false);
    };
    if withdrawn != 0 {
        return Ok(false);
    }
    // Under embargo: hidden from all other legs and briefs (`02-data-model.md` §8.5,
    // `05-work-lifecycle.md` §7.1). Even if `viewing_leg_id` is supplied, embargoed
    // claims are not returned until lifted by verdict or question close.
    let _ = viewing_leg_id;
    if embargo.is_some() {
        return Ok(false);
    }

    let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
    if origin == "measured" && (rc == RecordClass::Open || vendor_clearance < PrivacyClass::Private)
    {
        return Ok(false);
    }
    Ok(rc.is_visible_to(vendor_clearance, family))
}

/// Lifts the embargo on cards/claims tied to `series_id` (or its `(question, leg)`)
/// once a decisive verdict (`outcome != 'continue'`) has been recorded on `series_id`
/// (`05-work-lifecycle.md` §7.1, M2-T03b).
///
/// Appends `claim.changed` with `embargo: null` for each lifted claim and returns their IDs.
/// Refuses (or returns empty) if `verdict_id` is `continue`, which is not a verdict.
pub fn lift_embargo_on_verdict(
    ledger: &mut Ledger,
    series_id: &str,
    verdict_id: &str,
) -> Result<Vec<String>> {
    let verdict_row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT series, outcome FROM verdict WHERE id = ?1",
            [verdict_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (v_series, outcome) =
        verdict_row.ok_or_else(|| HxCoreError::NotFound(format!("verdict '{verdict_id}'")))?;
    if v_series != series_id {
        return Err(HxCoreError::Epistemic(format!(
            "verdict '{verdict_id}' belongs to series '{v_series}', not '{series_id}'"
        )));
    }
    // `continue` is a look that did not decide — NOT a verdict (`02-data-model.md` §5.5).
    if outcome == "continue" {
        return Ok(Vec::new());
    }

    let series_row: Option<(Option<String>, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT question, leg FROM series WHERE id = ?1",
            [series_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (s_question, s_leg) =
        series_row.ok_or_else(|| HxCoreError::NotFound(format!("series '{series_id}'")))?;

    let mut to_lift: Vec<String> = Vec::new();
    {
        let mut stmt = ledger.connection().prepare(
            "SELECT id, embargo, leg FROM claim \
             WHERE embargo IS NOT NULL AND withdrawn = 0 \
             ORDER BY id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let cid: String = r.get(0)?;
            let embargo_target: String = r.get(1)?;
            let claim_leg: Option<String> = r.get(2)?;

            let matches_series = embargo_target == series_id;
            let matches_question_and_leg = s_question.as_deref() == Some(embargo_target.as_str())
                && match (&s_leg, &claim_leg) {
                    (Some(sl), Some(cl)) => sl == cl,
                    (None, _) | (_, None) => true,
                };

            if matches_series || matches_question_and_leg {
                to_lift.push(cid);
            }
        }
    }

    for cid in &to_lift {
        ledger.append(
            "claim.changed",
            "runner",
            json!({
                "id": cid,
                "embargo": Value::Null,
                "reason": format!("verdict {verdict_id} on series {series_id}")
            }),
        )?;
    }
    Ok(to_lift)
}

/// Lifts the embargo on all claims embargoed on `question_id` or any series of `question_id`
/// once the question reaches state `closed` (`05-work-lifecycle.md` §7.1).
pub fn lift_embargo_on_question_closed(
    ledger: &mut Ledger,
    question_id: &str,
) -> Result<Vec<String>> {
    let state: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT state FROM question WHERE id = ?1",
            [question_id],
            |r| r.get(0),
        )
        .optional()?;
    let state = state.ok_or_else(|| HxCoreError::NotFound(format!("question '{question_id}'")))?;
    if state != "closed" {
        return Err(HxCoreError::Epistemic(format!(
            "cannot lift question embargo while question '{question_id}' is in state '{state}'"
        )));
    }

    let mut targets: BTreeSet<String> = BTreeSet::new();
    targets.insert(question_id.to_string());
    {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id FROM series WHERE question = ?1")?;
        let mut rows = stmt.query([question_id])?;
        while let Some(r) = rows.next()? {
            targets.insert(r.get(0)?);
        }
    }

    let mut to_lift = Vec::new();
    {
        let mut stmt = ledger.connection().prepare(
            "SELECT id, embargo FROM claim \
             WHERE embargo IS NOT NULL AND withdrawn = 0 \
             ORDER BY id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let cid: String = r.get(0)?;
            let emb: String = r.get(1)?;
            if targets.contains(&emb) {
                to_lift.push(cid);
            }
        }
    }

    for cid in &to_lift {
        ledger.append(
            "claim.changed",
            "runner",
            json!({
                "id": cid,
                "embargo": Value::Null,
                "reason": format!("question {question_id} closed")
            }),
        )?;
    }
    Ok(to_lift)
}

// ---------------------------------------------------------------------------
// Single deterministic DispatchGate (M2-05, M2-T03)
// ---------------------------------------------------------------------------

/// Filtered view of a claim returned by `facts` through [`DispatchGate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisibleClaim {
    pub id: String,
    pub kind: String,
    pub origin: String,
    pub statement: String,
    pub class: PrivacyClass,
    pub base: Option<String>,
    pub stale: bool,
    pub scope: Option<String>,
    pub value: Option<f64>,
    pub se: Option<f64>,
    pub jobs: Option<i64>,
    pub mechanism: Option<String>,
    pub count: Option<String>,
    pub cheapest_test: Option<String>,
    pub evidence: Vec<String>,
}

/// Answer produced by [`DispatchGate::filter_facts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilteredFacts {
    pub claims: Vec<VisibleClaim>,
    pub withheld: usize,
}

/// Filter parameters for `./ask runs` (`02-data-model.md` §8.4).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunsFilter {
    pub job: Option<String>,
    pub series: Option<String>,
    pub question: Option<String>,
    pub commit: Option<String>,
    pub artifact: Option<String>,
    pub base: Option<String>,
    pub limit: Option<usize>,
}

/// Filtered view of a trial returned by `runs` through [`DispatchGate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisibleTrial {
    pub id: String,
    pub job: String,
    pub series: String,
    pub idx: i64,
    pub arm: String,
    pub role: String,
    pub artifact: String,
    pub lead_in: bool,
    pub score: Option<f64>,
    pub evaluator_id: String,
    pub protocol_version: i64,
    pub job_state: String,
}

/// Answer produced by [`DispatchGate::filter_runs`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilteredRuns {
    pub trials: Vec<VisibleTrial>,
    pub withheld: usize,
}

/// Single deterministic gate enforcing privacy classes, `sealed_to` isolation,
/// D35 measurement privacy, and D26 sibling embargo on every brief and inbox answer
/// (`docs/spec/08-privacy-and-release.md` §3–§4, M2-05, M2-T03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchGate {
    pub vendor_clearance: PrivacyClass,
    pub family: String,
    pub leg_id: Option<String>,
    pub question_id: Option<String>,
}

impl DispatchGate {
    /// Creates a gate for a vendor with `(vendor_clearance, family)`.
    pub fn new(vendor_clearance: PrivacyClass, family: impl Into<String>) -> Self {
        Self {
            vendor_clearance,
            family: family.into(),
            leg_id: None,
            question_id: None,
        }
    }

    /// Creates a gate scoped to a specific leg and question (enabling sibling embargo checks).
    pub fn for_leg(
        vendor_clearance: PrivacyClass,
        family: impl Into<String>,
        leg_id: impl Into<String>,
        question_id: impl Into<String>,
    ) -> Self {
        Self {
            vendor_clearance,
            family: family.into(),
            leg_id: Some(leg_id.into()),
            question_id: Some(question_id.into()),
        }
    }

    /// Creates a gate directly from a computed [`VendorClearance`].
    /// Per `08-privacy-and-release.md` §3, a vendor cleared for `private` may see
    /// records `sealed_to` its own family (still refusing other families' `sealed`
    /// records), whereas an `open`-only vendor sees only `open` records.
    pub fn from_vendor_clearance(
        vc: &VendorClearance,
        leg_id: Option<String>,
        question_id: Option<String>,
    ) -> Self {
        Self {
            vendor_clearance: vc.effective_clearance_with_own_sealed(),
            family: vc.family.clone(),
            leg_id,
            question_id,
        }
    }

    /// Checks whether a file-drop verb is permitted for this vendor's clearance
    /// (`08-privacy-and-release.md` §3).
    pub fn check_verb_allowed(&self, verb: &str) -> Result<()> {
        if verb == "measure" && self.vendor_clearance < PrivacyClass::Private {
            return Err(HxCoreError::Epistemic(format!(
                "class: verb 'measure' refused for open-only family '{}' (D35/D36)",
                self.family
            )));
        }
        Ok(())
    }

    /// Verifies that a single record in `ledger` may be disclosed through this gate.
    ///
    /// Checks:
    /// 1. Privacy class <= `vendor_clearance` and `sealed_to` matches `self.family`.
    /// 2. D35: no measurement (`t*`, `j*`, `s*`, `v*`, `x*`, or `measured` claim) may be
    ///    disclosed to an `Open`-only vendor or marked `open`.
    /// 3. D26 embargo: embargoed claims and pre-verdict sibling trials/jobs/series are refused.
    pub fn check_record(&self, ledger: &Ledger, record_id: &str) -> Result<RecordClass> {
        // Pending leg id (compiling brief before leg.started is appended): allowed.
        if self.leg_id.as_deref() == Some(record_id) {
            let exists: i64 = ledger.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM leg WHERE id = ?1)",
                [record_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                if let Some(ref q_id) = self.question_id {
                    let q_cls = effective_class_of_record(ledger, q_id)?;
                    if !q_cls.is_visible_to(self.vendor_clearance, &self.family) {
                        return Err(HxCoreError::Epistemic(format!(
                            "class: question '{q_id}' exceeds clearance '{}' for family '{}'",
                            self.vendor_clearance.as_str(),
                            self.family
                        )));
                    }
                    return Ok(q_cls);
                }
                return Ok(RecordClass::Open);
            }
        }

        let Some((prefix, _)) = split_record_id(record_id) else {
            return Err(HxCoreError::NotFound(format!("record '{record_id}'")));
        };

        // S2 (D48): anchor sets (`n*`) and owner ratings never cross the dispatch gate.
        if prefix == "n" {
            return Err(HxCoreError::Epistemic(format!(
                "separation_s2: anchor set '{record_id}' cannot be disclosed to legs (D48)"
            )));
        }

        // S1 (D48): exploits (`z*`) are only visible to `judge-build` legs (never build/break/etc.).
        if prefix == "z" {
            let is_judge_build = match self.question_id.as_deref() {
                Some(q_id) => {
                    let q_kind: Option<String> = ledger
                        .connection()
                        .query_row("SELECT kind FROM question WHERE id = ?1", [q_id], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    q_kind.as_deref() == Some("judge-build")
                }
                None => false,
            };
            if !is_judge_build {
                return Err(HxCoreError::Epistemic(format!(
                    "separation_s1: exploit '{record_id}' is only visible to judge-build legs"
                )));
            }
        }

        // Claim-specific embargo + withdrawn + D35 checks.
        if prefix == "c" {
            #[allow(clippy::type_complexity)]
            let row: Option<(String, Option<String>, String, Option<String>, i64)> = ledger
                .connection()
                .query_row(
                    "SELECT class, sealed_to, origin, embargo, withdrawn FROM claim WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let (cls_s, sealed_to, origin, embargo, withdrawn) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("claim '{record_id}'")))?;
            if withdrawn != 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "embargo: claim '{record_id}' is withdrawn"
                )));
            }
            if embargo.is_some() {
                return Err(HxCoreError::Epistemic(format!(
                    "embargo: claim '{record_id}' is under embargo until verdict (D26)"
                )));
            }
            let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
            if origin == "measured" && rc == RecordClass::Open {
                return Err(HxCoreError::Epistemic(format!(
                    "class: D35 measured claim '{record_id}' cannot be open"
                )));
            }
            if origin == "measured" && self.vendor_clearance < PrivacyClass::Private {
                return Err(HxCoreError::Epistemic(format!(
                    "class: D35 measured claim '{record_id}' cannot reach open-only family '{}'",
                    self.family
                )));
            }
            if !rc.is_visible_to(self.vendor_clearance, &self.family) {
                return Err(HxCoreError::Epistemic(format!(
                    "class: claim '{record_id}' (class '{}') exceeds clearance '{}' for family '{}'",
                    rc.level().as_str(),
                    self.vendor_clearance.as_str(),
                    self.family
                )));
            }
            return Ok(rc);
        }

        // Measurement records (`t*`, `j*`, `s*`, `v*`, `x*`): D35 + sibling embargo.
        if matches!(prefix, "t" | "j" | "s" | "v" | "x") {
            let rc = effective_class_of_record(ledger, record_id)?;
            if self.vendor_clearance < PrivacyClass::Private {
                return Err(HxCoreError::Epistemic(format!(
                    "class: D35 measurement '{record_id}' refused for open-only family '{}'",
                    self.family
                )));
            }
            if !rc.is_visible_to(self.vendor_clearance, &self.family) {
                return Err(HxCoreError::Epistemic(format!(
                    "class: measurement '{record_id}' exceeds clearance '{}' for family '{}'",
                    self.vendor_clearance.as_str(),
                    self.family
                )));
            }
            if matches!(prefix, "t" | "j" | "s")
                && is_sibling_measurement_embargoed(
                    ledger,
                    prefix,
                    record_id,
                    self.leg_id.as_deref(),
                    self.question_id.as_deref(),
                )?
            {
                return Err(HxCoreError::Epistemic(format!(
                    "embargo: sibling measurement '{record_id}' hidden before verdict (D26)"
                )));
            }
            return Ok(rc);
        }

        // All other records (`q*`, `p*`, `b*`, `l*`, `u*`).
        let rc = effective_class_of_record(ledger, record_id)?;
        if !rc.is_visible_to(self.vendor_clearance, &self.family) {
            return Err(HxCoreError::Epistemic(format!(
                "class: record '{record_id}' (class '{}') exceeds clearance '{}' for family '{}'",
                rc.level().as_str(),
                self.vendor_clearance.as_str(),
                self.family
            )));
        }
        Ok(rc)
    }

    /// Gate check for a compiled brief: verifies `brief_class <= vendor_clearance`,
    /// verifies every referenced/cited record passes [`Self::check_record`], verifies
    /// `brief_class` is at least the strictest class of all cited records, and enforces D35
    /// on `Open` briefs (`08-privacy-and-release.md` §4, M2-05).
    pub fn check_brief(
        &self,
        ledger: &Ledger,
        brief_text: &str,
        brief_class: PrivacyClass,
        explicit_records: &[String],
    ) -> Result<PrivacyClass> {
        if brief_class > self.vendor_clearance {
            return Err(HxCoreError::Epistemic(format!(
                "class: brief class '{}' exceeds vendor clearance '{}' for family '{}'",
                brief_class.as_str(),
                self.vendor_clearance.as_str(),
                self.family
            )));
        }

        let mut all_ids: BTreeSet<String> = explicit_records.iter().cloned().collect();
        for id in extract_bracket_record_ids(brief_text) {
            all_ids.insert(id);
        }

        let mut strictest = RecordClass::Open;
        for rec_id in &all_ids {
            // S2 (D48): anchor sets (`n*`) and owner ratings never enter a leg brief.
            if let Some(("n", _)) = split_record_id(rec_id) {
                return Err(HxCoreError::Epistemic(format!(
                    "separation_s2: anchor set '{rec_id}' cannot appear in a leg brief"
                )));
            }
            // D35: no measurement record or price claim may appear in an Open brief.
            if brief_class == PrivacyClass::Open {
                if let Some((prefix, _)) = split_record_id(rec_id) {
                    if matches!(prefix, "t" | "j" | "s" | "v" | "x") {
                        return Err(HxCoreError::Epistemic(format!(
                            "class: D35 measurement '{rec_id}' cannot appear in an 'open' brief"
                        )));
                    }
                    if prefix == "c" {
                        let kind_origin: Option<(String, String)> = ledger
                            .connection()
                            .query_row(
                                "SELECT kind, origin FROM claim WHERE id = ?1",
                                [rec_id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        if let Some((kind, origin)) = kind_origin {
                            if origin == "measured" || kind == "price" {
                                return Err(HxCoreError::Epistemic(format!(
                                    "class: D35 measured/price claim '{rec_id}' cannot appear in an 'open' brief"
                                )));
                            }
                        }
                    }
                }
            }

            let rc = self.check_record(ledger, rec_id)?;
            strictest = strictest.strictest(&rc)?;
        }

        let strictest_level = strictest.level();
        if strictest_level > self.vendor_clearance {
            return Err(HxCoreError::Epistemic(format!(
                "class: brief source class '{}' exceeds clearance '{}' for family '{}'",
                strictest_level.as_str(),
                self.vendor_clearance.as_str(),
                self.family
            )));
        }
        if brief_class < strictest_level {
            return Err(HxCoreError::Epistemic(format!(
                "class: brief marked '{}' contains stricter '{}' source record",
                brief_class.as_str(),
                strictest_level.as_str()
            )));
        }
        Ok(brief_class.strictest(strictest_level))
    }

    /// Filters `facts` claims from `ledger` through this gate (`02-data-model.md` §8.5,
    /// `08-privacy-and-release.md` §3–§4, M2-T03b).
    ///
    /// Withheld claims are counted in `withheld` without disclosing their existence or IDs.
    pub fn filter_facts(
        &self,
        ledger: &Ledger,
        topic: Option<&str>,
        kind: Option<&str>,
        current_base: Option<&str>,
    ) -> Result<FilteredFacts> {
        let topic_lc = topic
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty());

        let mut stmt = ledger.connection().prepare(
            "SELECT id, kind, origin, statement, class, sealed_to, base, stale, embargo, \
                    withdrawn, scope, topics, pool, value, se, jobs, mechanism, \
                    count_behind, cheapest_test, evidence \
             FROM claim \
             WHERE withdrawn = 0 \
             ORDER BY added_at DESC, id ASC",
        )?;

        let mut claims = Vec::new();
        let mut withheld = 0usize;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let c_kind: String = r.get(1)?;
            let origin: String = r.get(2)?;
            let statement: String = r.get(3)?;
            let cls_s: String = r.get(4)?;
            let sealed_to: Option<String> = r.get(5)?;
            let base: Option<String> = r.get(6)?;
            let stale: bool = r.get::<_, i64>(7)? != 0;
            let embargo: Option<String> = r.get(8)?;
            let scope: Option<String> = r.get(10)?;
            let topics_raw: String = r.get(11)?;
            let pool: Option<String> = r.get(12)?;
            let value: Option<f64> = r.get(13)?;
            let se: Option<f64> = r.get(14)?;
            let jobs: Option<i64> = r.get(15)?;
            let mechanism: Option<String> = r.get(16)?;
            let count: Option<String> = r.get(17)?;
            let cheapest_test: Option<String> = r.get(18)?;
            let evidence_raw: String = r.get(19)?;

            if let Some(k) = kind {
                if c_kind != k {
                    continue;
                }
            }

            // Topic filter: matches topics array or pool.
            if let Some(ref wanted_topic) = topic_lc {
                let topics: Vec<String> = serde_json::from_str(&topics_raw).unwrap_or_default();
                let topic_hit = topics
                    .iter()
                    .any(|t| t.trim().eq_ignore_ascii_case(wanted_topic))
                    || pool
                        .as_deref()
                        .is_some_and(|p| p.trim().eq_ignore_ascii_case(wanted_topic));
                if !topic_hit {
                    continue;
                }
            }

            // Base filter (`02-data-model.md` §8.5): claims of another base are returned only
            // when marked `stale` or when they name no base.
            if let Some(cur_base) = current_base {
                if let Some(ref cb) = base {
                    if cb != cur_base && !stale {
                        continue;
                    }
                }
            }

            // Embargo check (D26).
            if embargo.is_some() {
                withheld += 1;
                continue;
            }

            // Privacy class + D35 check.
            let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
            let d35_blocked = origin == "measured"
                && (rc == RecordClass::Open || self.vendor_clearance < PrivacyClass::Private);
            if d35_blocked || !rc.is_visible_to(self.vendor_clearance, &self.family) {
                withheld += 1;
                continue;
            }

            let evidence: Vec<String> = serde_json::from_str(&evidence_raw).unwrap_or_default();
            claims.push(VisibleClaim {
                id,
                kind: c_kind,
                origin,
                statement,
                class: rc.level(),
                base,
                stale,
                scope,
                value,
                se,
                jobs,
                mechanism,
                count,
                cheapest_test,
                evidence,
            });
        }

        Ok(FilteredFacts { claims, withheld })
    }

    /// Filters stored trials for `./ask runs` through this gate (`02-data-model.md` §8.4,
    /// `08-privacy-and-release.md` §3–§4, M2-T03b).
    ///
    /// Enforces:
    /// - D35: `Open`-only vendors receive zero of our trials (all matching trials counted in `withheld`).
    /// - Sealed isolation: trials of a question sealed to another family are withheld.
    /// - D26 embargo: trials of a sibling leg on the same question are withheld until that
    ///   series has a decisive verdict (or the question closes).
    pub fn filter_runs(&self, ledger: &Ledger, filter: &RunsFilter) -> Result<FilteredRuns> {
        let mut stmt = ledger.connection().prepare(
            "SELECT t.id, t.job, j.series, t.idx, t.arm, t.role, t.artifact, t.lead_in, \
                    t.score, j.evaluator_id, j.protocol_version, j.state, j.commit_hash, \
                    s.base, s.question, s.leg, s.use \
             FROM trial t \
             JOIN job j ON t.job = j.id \
             JOIN series s ON j.series = s.id \
             ORDER BY j.created_at DESC, t.idx ASC",
        )?;

        let mut trials = Vec::new();
        let mut withheld = 0usize;
        let limit = filter.limit.unwrap_or(usize::MAX);

        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let t_id: String = r.get(0)?;
            let job_id: String = r.get(1)?;
            let series_id: String = r.get(2)?;
            let idx: i64 = r.get(3)?;
            let arm: String = r.get(4)?;
            let role: String = r.get(5)?;
            let artifact: String = r.get(6)?;
            let lead_in: bool = r.get::<_, i64>(7)? != 0;
            let score: Option<f64> = r.get(8)?;
            let evaluator_id: String = r.get(9)?;
            let protocol_version: i64 = r.get(10)?;
            let job_state: String = r.get(11)?;
            let commit_hash: String = r.get(12)?;
            let base_id: String = r.get(13)?;
            let s_question: Option<String> = r.get(14)?;
            let s_leg: Option<String> = r.get(15)?;
            let _s_use: String = r.get(16)?;

            if filter.job.as_deref().is_some_and(|v| v != job_id)
                || filter.series.as_deref().is_some_and(|v| v != series_id)
                || filter
                    .question
                    .as_deref()
                    .is_some_and(|v| s_question.as_deref() != Some(v))
                || filter.commit.as_deref().is_some_and(|v| v != commit_hash)
                || filter.artifact.as_deref().is_some_and(|v| v != artifact)
                || filter.base.as_deref().is_some_and(|v| v != base_id)
            {
                continue;
            }

            // D35: every measurement of ours is at least `private`; open-only sees none.
            if self.vendor_clearance < PrivacyClass::Private {
                withheld += 1;
                continue;
            }

            // Question class / sealed_to check.
            if let Some(ref q_id) = s_question {
                let q_cls = effective_class_of_record(ledger, q_id)?;
                let eff = q_cls.strictest(&RecordClass::Private)?;
                if !eff.is_visible_to(self.vendor_clearance, &self.family) {
                    withheld += 1;
                    continue;
                }
            }

            // Sibling embargo check (D26): hide sibling trials on the same question until
            // the series has a decisive verdict or the question is closed.
            if is_sibling_series_embargoed(
                ledger,
                &series_id,
                s_question.as_deref(),
                s_leg.as_deref(),
                self.leg_id.as_deref(),
                self.question_id.as_deref(),
            )? {
                withheld += 1;
                continue;
            }

            if trials.len() < limit {
                trials.push(VisibleTrial {
                    id: t_id,
                    job: job_id,
                    series: series_id,
                    idx,
                    arm,
                    role,
                    artifact,
                    lead_in,
                    score,
                    evaluator_id,
                    protocol_version,
                    job_state,
                });
            }
        }

        Ok(FilteredRuns { trials, withheld })
    }

    /// Returns the board of active legs visible to this vendor (`05-work-lifecycle.md` §7.1,
    /// `08-privacy-and-release.md` §3, D29): who is working on what, never findings.
    pub fn filter_board(&self, ledger: &Ledger) -> Result<Vec<BoardEntry>> {
        let mut stmt = ledger.connection().prepare(
            "SELECT l.question, q.kind, q.pool, l.family, l.state, q.class, q.sealed_to \
             FROM leg l JOIN question q ON l.question = q.id \
             WHERE l.state IN ('starting', 'running', 'waiting') \
             ORDER BY l.question ASC, l.family ASC, l.id ASC",
        )?;
        let mut out = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let cls_s: String = r.get(5)?;
            let sealed_to: Option<String> = r.get(6)?;
            let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
            if !rc.is_visible_to(self.vendor_clearance, &self.family) {
                continue;
            }
            out.push(BoardEntry {
                question: r.get(0)?,
                kind: r.get(1)?,
                pool: r.get(2)?,
                family: r.get(3)?,
                state: r.get(4)?,
            });
        }
        Ok(out)
    }

    /// Final deterministic verification on any JSON inbox answer before delivery to a leg
    /// (`08-privacy-and-release.md` §4, M2-05).
    ///
    /// Inspects every record ID referenced in `answer` (`claims[].id`, `trials[].id`,
    /// `board[].question`, `job`, `series`, `verdict`, `claim`) and rejects any record
    /// that violates clearance, `sealed_to`, D35, or D26 embargo.
    pub fn check_inbox_answer(&self, ledger: &Ledger, answer: &Value) -> Result<()> {
        let Some(obj) = answer.as_object() else {
            return Ok(());
        };

        // D35: open-only vendor must never receive card measurement results or trials.
        if self.vendor_clearance < PrivacyClass::Private {
            if let Some(arr) = obj.get("trials").and_then(Value::as_array) {
                if !arr.is_empty() {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: D35 inbox answer leaks {} trial(s) to open-only family '{}'",
                        arr.len(),
                        self.family
                    )));
                }
            }
            if obj.get("mean").is_some() || obj.get("se").is_some() || obj.get("verdict").is_some()
            {
                return Err(HxCoreError::Epistemic(format!(
                    "class: D35 inbox answer leaks measurement numbers to open-only family '{}'",
                    self.family
                )));
            }
        }

        // Recursively inspect every record reference anywhere inside `answer`
        // (including `piece`, `base`, `leg`, `goal`, `plan`, `judge`, `exploit`,
        // `anchor_set`, `observation`, `action`, and nested `evidence[]` / `sources[]`).
        self.check_inbox_value_recursive(ledger, None, answer)?;

        Ok(())
    }

    fn check_inbox_value_recursive(
        &self,
        ledger: &Ledger,
        parent_key: Option<&str>,
        value: &Value,
    ) -> Result<()> {
        const RECORD_KEY_NAMES: &[&str] = &[
            "id",
            "claim",
            "job",
            "series",
            "verdict",
            "question",
            "piece",
            "base",
            "leg",
            "goal",
            "plan",
            "judge",
            "exploit",
            "anchor_set",
            "observation",
            "action",
            "parent",
            "record",
            "source",
            "target_question",
        ];
        const RECORD_LIST_KEYS: &[&str] = &[
            "evidence",
            "sources",
            "depends_on",
            "jobs",
            "verdicts",
            "pieces",
            "claims",
            "trials",
            "observations",
            "anchors",
            "exploits",
            "records",
        ];

        match value {
            Value::Object(map) => {
                for (k, v) in map {
                    self.check_inbox_value_recursive(ledger, Some(k.as_str()), v)?;
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.check_inbox_value_recursive(ledger, parent_key, item)?;
                }
            }
            Value::String(s) => {
                let is_record_field = parent_key.is_some_and(|k| {
                    RECORD_KEY_NAMES.contains(&k) || RECORD_LIST_KEYS.contains(&k)
                });
                if is_record_field && is_known_record_id(s) {
                    self.check_record(ledger, s)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn is_sibling_measurement_embargoed(
    ledger: &Ledger,
    prefix: &str,
    record_id: &str,
    viewing_leg: Option<&str>,
    viewing_question: Option<&str>,
) -> Result<bool> {
    let series_row: Option<(String, Option<String>, Option<String>)> = match prefix {
        "s" => ledger
            .connection()
            .query_row(
                "SELECT id, question, leg FROM series WHERE id = ?1",
                [record_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?,
        "j" => ledger
            .connection()
            .query_row(
                "SELECT s.id, s.question, s.leg FROM job j JOIN series s ON j.series = s.id WHERE j.id = ?1",
                [record_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?,
        "t" => ledger
            .connection()
            .query_row(
                "SELECT s.id, s.question, s.leg FROM trial t \
                 JOIN job j ON t.job = j.id \
                 JOIN series s ON j.series = s.id \
                 WHERE t.id = ?1",
                [record_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?,
        _ => return Ok(false),
    };
    let Some((series_id, s_question, s_leg)) = series_row else {
        return Ok(false);
    };
    is_sibling_series_embargoed(
        ledger,
        &series_id,
        s_question.as_deref(),
        s_leg.as_deref(),
        viewing_leg,
        viewing_question,
    )
}

fn is_sibling_series_embargoed(
    ledger: &Ledger,
    series_id: &str,
    series_question: Option<&str>,
    series_leg: Option<&str>,
    viewing_leg: Option<&str>,
    viewing_question: Option<&str>,
) -> Result<bool> {
    let (Some(sq), Some(vq)) = (series_question, viewing_question) else {
        return Ok(false);
    };
    if sq != vq {
        return Ok(false);
    }
    // If same leg, it is its own series, not a sibling's.
    if let (Some(sl), Some(vl)) = (series_leg, viewing_leg) {
        if sl == vl {
            return Ok(false);
        }
    } else if series_leg.is_none() {
        return Ok(false);
    }

    // If the question is closed, sibling embargo has lifted.
    let q_state: Option<String> = ledger
        .connection()
        .query_row("SELECT state FROM question WHERE id = ?1", [sq], |r| {
            r.get(0)
        })
        .optional()?;
    if q_state.as_deref() == Some("closed") {
        return Ok(false);
    }

    // Check if the series has a decisive verdict (outcome != 'continue').
    let has_verdict: i64 = ledger.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM verdict WHERE series = ?1 AND outcome <> 'continue')",
        [series_id],
        |r| r.get(0),
    )?;
    Ok(has_verdict == 0)
}

// ---------------------------------------------------------------------------
// `hx class` support: `change_record_class` (`09-owner-controls.md`, M2-05)
// ---------------------------------------------------------------------------

/// Outcome returned by [`change_record_class`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassChangeResult {
    pub record_id: String,
    pub from: PrivacyClass,
    pub to: PrivacyClass,
    pub sealed_to: Option<String>,
    pub event_type: Option<String>,
    pub event_seq: Option<u64>,
    pub changed: bool,
}

/// Changes the privacy class of one record (`hx class`, `docs/spec/09-owner-controls.md`,
/// `docs/spec/08-privacy-and-release.md` §1, M2-05).
///
/// Rules:
/// - **Lowering** (`new_class < current_class`):
///   - Requires a non-empty `reason`.
///   - Refuses if ANY source record of `record_id` is stricter than `new_class`
///     (since a derived record takes the strictest class of its sources).
///   - Refuses lowering a `measured` claim to `Open` (D35: measurements stay `private`
///     until an approved release makes them `open`).
///   - Does **NOT** travel to derived records (records derived from `record_id` keep their class).
///   - Writes a `class.lowered` event with `by: "owner"`.
/// - **Raising** (`new_class > current_class`, or changing `sealed_to` while `Sealed`):
///   - Requires NO `reason` (optional).
///   - Requires non-empty `sealed_to` when `new_class == PrivacyClass::Sealed`.
///   - Writes a `class.changed` event with `by: "owner"`.
pub fn change_record_class(
    ledger: &mut Ledger,
    record_id: &str,
    new_class: PrivacyClass,
    sealed_to: Option<&str>,
    reason: Option<&str>,
) -> Result<ClassChangeResult> {
    let sealed_clean = sealed_to.map(str::trim).filter(|s| !s.is_empty());
    if new_class == PrivacyClass::Sealed && sealed_clean.is_none() {
        return Err(HxCoreError::Epistemic(
            "class: raising to 'sealed' requires --to-family (sealed_to)".to_string(),
        ));
    }
    if new_class != PrivacyClass::Sealed && sealed_clean.is_some() {
        return Err(HxCoreError::Epistemic(
            "class: sealed_to is only valid when target class is 'sealed'".to_string(),
        ));
    }

    let info = load_classifiable_record(ledger, record_id)?;

    if new_class == PrivacyClass::Sealed && matches!(info.table, "base" | "goal") {
        return Err(HxCoreError::Epistemic(format!(
            "class: {} record '{record_id}' cannot be marked 'sealed'",
            info.table
        )));
    }

    // No-op if already at exact target class & sealed_to.
    if info.class == new_class && info.sealed_to.as_deref() == sealed_clean {
        return Ok(ClassChangeResult {
            record_id: record_id.to_string(),
            from: info.class,
            to: new_class,
            sealed_to: sealed_clean.map(str::to_string),
            event_type: None,
            event_seq: None,
            changed: false,
        });
    }

    let reason_clean = reason.map(str::trim).filter(|s| !s.is_empty());
    let resealing_family = info.class == PrivacyClass::Sealed
        && new_class == PrivacyClass::Sealed
        && info.sealed_to.as_deref() != sealed_clean;

    if new_class < info.class {
        // Lowering path: requires owner reason + D35 + source-class check.
        let reason_str = reason_clean.ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "class: lowering '{record_id}' from '{}' to '{}' requires a non-empty reason",
                info.class.as_str(),
                new_class.as_str()
            ))
        })?;

        if info.is_measured_claim && new_class == PrivacyClass::Open {
            return Err(HxCoreError::Epistemic(format!(
                "class: D35 refuses lowering measured claim '{record_id}' to 'open'"
            )));
        }

        // Check every direct source record: propagate lookup errors and refuse if ANY
        // source is stricter than `new_class`.
        for src_id in &info.sources {
            let src_cls = effective_class_of_record(ledger, src_id)?;
            if src_cls.level() > new_class {
                return Err(HxCoreError::Epistemic(format!(
                    "class: cannot lower '{record_id}' to '{}': source '{src_id}' has stricter class '{}'",
                    new_class.as_str(),
                    src_cls.level().as_str()
                )));
            }
        }

        let ev = ledger.append(
            "class.lowered",
            "owner",
            json!({
                "record": record_id,
                "from": info.class.as_str(),
                "to": new_class.as_str(),
                "reason": reason_str,
            }),
        )?;

        Ok(ClassChangeResult {
            record_id: record_id.to_string(),
            from: info.class,
            to: new_class,
            sealed_to: None,
            event_type: Some(ev.event_type),
            event_seq: Some(ev.seq),
            changed: true,
        })
    } else {
        // Re-sealing from Sealed(A) -> Sealed(B) changes which family can read the record:
        // require a non-empty reason and verify no source is sealed to a conflicting family.
        if resealing_family && reason_clean.is_none() {
            return Err(HxCoreError::Epistemic(format!(
                "class: re-sealing '{record_id}' from '{:?}' to '{:?}' requires a non-empty reason",
                info.sealed_to, sealed_clean
            )));
        }
        if let Some(target_fam) = sealed_clean {
            for src_id in &info.sources {
                let src_cls = effective_class_of_record(ledger, src_id)?;
                if let Some(src_fam) = src_cls.sealed_to() {
                    if src_fam != target_fam {
                        return Err(HxCoreError::Epistemic(format!(
                            "class: cannot seal '{record_id}' to '{target_fam}': source '{src_id}' is sealed to '{src_fam}'"
                        )));
                    }
                }
            }
        }

        let mut data = serde_json::Map::new();
        data.insert("record".to_string(), Value::String(record_id.to_string()));
        data.insert(
            "from".to_string(),
            Value::String(info.class.as_str().to_string()),
        );
        data.insert(
            "to".to_string(),
            Value::String(new_class.as_str().to_string()),
        );
        if let Some(fam) = sealed_clean {
            data.insert("sealed_to".to_string(), Value::String(fam.to_string()));
        }
        if let Some(r) = reason_clean {
            data.insert("reason".to_string(), Value::String(r.to_string()));
        }
        let ev = ledger.append("class.changed", "owner", Value::Object(data))?;

        Ok(ClassChangeResult {
            record_id: record_id.to_string(),
            from: info.class,
            to: new_class,
            sealed_to: sealed_clean.map(str::to_string),
            event_type: Some(ev.event_type),
            event_seq: Some(ev.seq),
            changed: true,
        })
    }
}

struct ClassifiableRecord {
    table: &'static str,
    class: PrivacyClass,
    sealed_to: Option<String>,
    is_measured_claim: bool,
    sources: Vec<String>,
}

fn load_classifiable_record(ledger: &Ledger, record_id: &str) -> Result<ClassifiableRecord> {
    let Some((prefix, _)) = split_record_id(record_id) else {
        return Err(HxCoreError::NotFound(format!("record '{record_id}'")));
    };
    let conn = ledger.connection();
    match prefix {
        "q" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(
                String,
                Option<String>,
                String,
                Option<String>,
                Option<String>,
            )> = conn
                .query_row(
                    "SELECT class, sealed_to, sources, price, base FROM question WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let (cls, sealed_to, sources_json, price, base) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("question '{record_id}'")))?;
            let mut sources: Vec<String> = serde_json::from_str(&sources_json).unwrap_or_default();
            if let Some(p) = price {
                sources.push(p);
            }
            if let Some(b) = base {
                sources.push(b);
            }
            Ok(ClassifiableRecord {
                table: "question",
                class: PrivacyClass::parse(&cls)?,
                sealed_to,
                is_measured_claim: false,
                sources,
            })
        }
        "c" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(
                String,
                Option<String>,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )> = conn
                .query_row(
                    "SELECT class, sealed_to, origin, evidence, depends_on, verdict, base, leg \
                     FROM claim WHERE id = ?1",
                    [record_id],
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
                        ))
                    },
                )
                .optional()?;
            let (cls, sealed_to, origin, ev_json, dep_json, verdict, base, leg) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("claim '{record_id}'")))?;
            let mut sources: Vec<String> = serde_json::from_str(&ev_json).unwrap_or_default();
            if let Some(deps) = dep_json {
                let dep_list: Vec<String> = serde_json::from_str(&deps).unwrap_or_default();
                sources.extend(dep_list);
            }
            if let Some(v) = verdict {
                sources.push(v);
            }
            if let Some(b) = base {
                sources.push(b);
            }
            if let Some(l) = leg {
                sources.push(l);
            }
            Ok(ClassifiableRecord {
                table: "claim",
                class: PrivacyClass::parse(&cls)?,
                sealed_to,
                is_measured_claim: origin == "measured",
                sources,
            })
        }
        "p" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )> = conn
                .query_row(
                    "SELECT class, sealed_to, question, base, verdict FROM piece WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let (cls, sealed_to, question, base, verdict) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("piece '{record_id}'")))?;
            let mut sources = Vec::new();
            if let Some(q) = question {
                sources.push(q);
            }
            if let Some(b) = base {
                sources.push(b);
            }
            if let Some(v) = verdict {
                sources.push(v);
            }
            Ok(ClassifiableRecord {
                table: "piece",
                class: PrivacyClass::parse(&cls)?,
                sealed_to,
                is_measured_claim: false,
                sources,
            })
        }
        "b" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(String, Option<String>, String, Option<String>)> = conn
                .query_row(
                    "SELECT class, parent, pieces, verdict FROM base WHERE id = ?1",
                    [record_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let (cls, parent, pieces_json, verdict) =
                row.ok_or_else(|| HxCoreError::NotFound(format!("base '{record_id}'")))?;
            let mut sources: Vec<String> = serde_json::from_str(&pieces_json).unwrap_or_default();
            if let Some(p) = parent {
                sources.push(p);
            }
            if let Some(v) = verdict {
                sources.push(v);
            }
            Ok(ClassifiableRecord {
                table: "base",
                class: PrivacyClass::parse(&cls)?,
                sealed_to: None,
                is_measured_claim: false,
                sources,
            })
        }
        "g" => {
            let cls: Option<String> = conn
                .query_row("SELECT class FROM goal WHERE id = ?1", [record_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let cls = cls.ok_or_else(|| HxCoreError::NotFound(format!("goal '{record_id}'")))?;
            Ok(ClassifiableRecord {
                table: "goal",
                class: PrivacyClass::parse(&cls)?,
                sealed_to: None,
                is_measured_claim: false,
                sources: Vec::new(),
            })
        }
        _ => Err(HxCoreError::NotFound(format!(
            "record '{record_id}' is not a classifiable question, claim, piece, base, or goal"
        ))),
    }
}

// ---------------------------------------------------------------------------
// M2-T03a: Seeded 1,000-schedule random dispatch property tester
// ---------------------------------------------------------------------------

/// Summary report from [`run_m2_t03a_random_dispatch_schedules`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct M2T03aReport {
    pub seed: u64,
    pub schedules_tested: usize,
    pub dispatches_checked: usize,
    pub dispatches_allowed: usize,
    pub dispatches_refused: usize,
    pub derived_records_checked: usize,
    pub conflicting_sealed_refused: usize,
    pub clearance_leaks: usize,
    pub inheritance_violations: usize,
}

impl M2T03aReport {
    /// Returns `true` iff zero leaks and zero inheritance violations occurred across all schedules.
    pub fn passed(&self) -> bool {
        self.clearance_leaks == 0 && self.inheritance_violations == 0
    }
}

/// Deterministic SplitMix64 PRNG so seeded tests are 100% reproducible with zero external RNG deps.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

/// Runs the M2-T03a random-schedule property test (`docs/milestones/M2.md` M2-T03):
/// generates `count` (default 1,000) random schedules of classes, vendor clearances,
/// quota states, derived source graphs, embargoed records, and D35 measurements.
///
/// Prints the seed and verifies:
/// 1. Zero briefs or inbox answers ever leak a record above vendor clearance, sealed to
///    another family, under embargo, or carrying a measurement in an `Open` brief (D35).
/// 2. Every derived record inherits the strictest class of its sources (and conflicting
///    `Sealed(f1)` + `Sealed(f2)` combinations are refused).
pub fn run_m2_t03a_random_dispatch_schedules(seed: u64, count: usize) -> Result<M2T03aReport> {
    eprintln!("M2-T03a random dispatch schedule check: seed={seed}, schedules={count}");

    let mut rng = SplitMix64::new(seed);
    let families = ["claude", "gpt", "gemini"];
    let providers = ["claude", "codex", "agy"];

    // Build a real temporary Ledger populated with records across every privacy class,
    // D35 measurement, D26 embargo, S2 anchor set, and S1 exploit so every schedule
    // exercises real `compute_derived_class`, `DispatchGate::check_record`,
    // `DispatchGate::check_brief`, and `DispatchGate::check_inbox_answer`.
    let tmp_dir = std::env::temp_dir().join(format!("hx_m2_t03a_{}_{}", std::process::id(), seed));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let mut ledger = Ledger::open(&tmp_dir)?;

    let report = run_m2_t03a_on_ledger(&mut ledger, &mut rng, &families, &providers, seed, count);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    report
}

fn run_m2_t03a_on_ledger(
    ledger: &mut Ledger,
    rng: &mut SplitMix64,
    families: &[&str; 3],
    providers: &[&str; 3],
    seed: u64,
    count: usize,
) -> Result<M2T03aReport> {
    #[derive(Clone)]
    struct LedgerFixtureRecord {
        id: String,
        origin: &'static str,
        class: RecordClass,
        is_measurement: bool,
        embargoed: bool,
        is_anchor: bool,
        is_exploit: bool,
    }

    let charter_blob = ledger.store_blob(b"[goal]\nstatement = \"m2-t03a\"\n")?;
    ledger.append(
        "charter.recorded",
        "owner",
        json!({"id": "g1", "charter": charter_blob, "state": "active", "class": "private"}),
    )?;
    let lock_hash = "a".repeat(64);
    ledger.append(
        "judge.changed",
        "owner",
        json!({"id": "k1", "goal": "g1", "state": "locked", "version": 1, "kind": "program", "lock_hash": lock_hash}),
    )?;
    ledger.append(
        "anchors.recorded",
        "bench",
        json!({"id": "n1", "goal": "g1", "hash": "b".repeat(64)}),
    )?;
    ledger.append(
        "exploit.changed",
        "bench",
        json!({"id": "z1", "judge": "k1", "state": "open", "mechanism": "m2-t03a", "commit": "exp1"}),
    )?;
    ledger.append(
        "question.created",
        "owner",
        json!({"id": "q1", "kind": "build", "statement": "open q", "class": "open", "origin": "owner", "card_allowance": 4}),
    )?;
    ledger.append(
        "question.created",
        "owner",
        json!({"id": "q2", "kind": "build", "statement": "private q", "class": "private", "origin": "owner", "card_allowance": 4}),
    )?;
    ledger.append(
        "leg.started",
        "runner",
        json!({"id": "l1", "question": "q2", "family": "claude", "provider": "claude", "model": "m", "tool_version": "1", "state": "running"}),
    )?;
    ledger.append(
        "leg.started",
        "runner",
        json!({"id": "l2", "question": "q2", "family": "gpt", "provider": "codex", "model": "m", "tool_version": "1", "state": "running"}),
    )?;
    ledger.append(
        "artifact.built",
        "bench",
        json!({"hash": "art_base", "commit": "cm0", "use": "base", "toolchain": "t", "flags": "f"}),
    )?;
    ledger.append(
        "base.changed",
        "bench",
        json!({"id": "b1", "commit": "cm0", "artifact": "art_base", "origin": "ours", "lineage": "main", "class": "private"}),
    )?;
    ledger.append(
        "artifact.built",
        "bench",
        json!({"hash": "art1", "commit": "cm1", "use": "candidate", "toolchain": "t", "flags": "f"}),
    )?;
    ledger.append(
        "series.opened",
        "bench",
        json!({"id": "s1", "question": "q2", "leg": "l1", "use": "candidate", "base": "b1", "base_artifact": "art_base", "artifact": "art1", "evaluator_id": "eval0", "protocol_version": 1, "judge_lock": lock_hash}),
    )?;

    struct ClaimFixtureSpec {
        cid: &'static str,
        kind: &'static str,
        cls: &'static str,
        sealed_to: Option<&'static str>,
        embargo: Option<&'static str>,
        origin: &'static str,
    }
    let mut fixtures: Vec<LedgerFixtureRecord> = Vec::new();
    let claim_specs = [
        ClaimFixtureSpec {
            cid: "c1",
            kind: "fact",
            cls: "open",
            sealed_to: None,
            embargo: None,
            origin: "read",
        },
        ClaimFixtureSpec {
            cid: "c2",
            kind: "fact",
            cls: "private",
            sealed_to: None,
            embargo: None,
            origin: "derived",
        },
        ClaimFixtureSpec {
            cid: "c3",
            kind: "fact",
            cls: "sealed",
            sealed_to: Some("claude"),
            embargo: None,
            origin: "derived",
        },
        ClaimFixtureSpec {
            cid: "c4",
            kind: "fact",
            cls: "sealed",
            sealed_to: Some("gpt"),
            embargo: None,
            origin: "derived",
        },
        ClaimFixtureSpec {
            cid: "c5",
            kind: "fact",
            cls: "sealed",
            sealed_to: Some("gemini"),
            embargo: None,
            origin: "derived",
        },
        ClaimFixtureSpec {
            cid: "c6",
            kind: "fact",
            cls: "private",
            sealed_to: None,
            embargo: None,
            origin: "measured",
        },
        ClaimFixtureSpec {
            cid: "c7",
            kind: "fact",
            cls: "sealed",
            sealed_to: Some("claude"),
            embargo: None,
            origin: "measured",
        },
        ClaimFixtureSpec {
            cid: "c8",
            kind: "fact",
            cls: "private",
            sealed_to: None,
            embargo: Some("s1"),
            origin: "derived",
        },
        ClaimFixtureSpec {
            cid: "c9",
            kind: "fact",
            cls: "open",
            sealed_to: None,
            embargo: None,
            origin: "observed",
        },
    ];
    for ClaimFixtureSpec {
        cid,
        kind,
        cls,
        sealed_to,
        embargo,
        origin,
    } in claim_specs
    {
        let by = match origin {
            "measured" => "bench",
            "observed" => "watcher",
            _ => "runner",
        };
        let mut obj = json!({
            "id": cid,
            "kind": kind,
            "statement": format!("fixture {cid}"),
            "origin": origin,
            "class": cls,
        });
        if let Some(fam) = sealed_to {
            obj.as_object_mut()
                .unwrap()
                .insert("sealed_to".to_string(), json!(fam));
        }
        if let Some(emb) = embargo {
            obj.as_object_mut()
                .unwrap()
                .insert("embargo".to_string(), json!(emb));
        }
        ledger.append("claim.added", by, obj)?;
        let rc = RecordClass::from_parts(Some(cls), sealed_to)?;
        fixtures.push(LedgerFixtureRecord {
            id: cid.to_string(),
            origin,
            class: rc,
            is_measurement: origin == "measured",
            embargoed: embargo.is_some(),
            is_anchor: false,
            is_exploit: false,
        });
    }
    fixtures.push(LedgerFixtureRecord {
        id: "s1".to_string(),
        origin: "measured",
        class: RecordClass::Private,
        is_measurement: true,
        embargoed: true, // sibling embargo for leg l2 on q2 before verdict
        is_anchor: false,
        is_exploit: false,
    });
    fixtures.push(LedgerFixtureRecord {
        id: "n1".to_string(),
        origin: "owner",
        class: RecordClass::Private,
        is_measurement: false,
        embargoed: false,
        is_anchor: true,
        is_exploit: false,
    });
    fixtures.push(LedgerFixtureRecord {
        id: "z1".to_string(),
        origin: "derived",
        class: RecordClass::Private,
        is_measurement: false,
        embargoed: false,
        is_anchor: false,
        is_exploit: true,
    });

    let mut report = M2T03aReport {
        seed,
        schedules_tested: 0,
        dispatches_checked: 0,
        dispatches_allowed: 0,
        dispatches_refused: 0,
        derived_records_checked: 0,
        conflicting_sealed_refused: 0,
        clearance_leaks: 0,
        inheritance_violations: 0,
    };

    for _sched_idx in 0..count {
        report.schedules_tested += 1;

        let mut clearances: BTreeMap<&str, PrivacyClass> = BTreeMap::new();
        let mut quota_open: BTreeMap<&str, bool> = BTreeMap::new();
        for (&fam, &prov) in families.iter().zip(providers.iter()) {
            let c = if prov == "agy" {
                match rng.gen_range(10) {
                    0..=6 => PrivacyClass::Open,
                    7..=8 => PrivacyClass::Private,
                    _ => PrivacyClass::Sealed,
                }
            } else {
                match rng.gen_range(3) {
                    0 => PrivacyClass::Open,
                    1 => PrivacyClass::Private,
                    _ => PrivacyClass::Sealed,
                }
            };
            clearances.insert(fam, c);
            quota_open.insert(fam, rng.gen_range(4) != 0);
        }

        for _ in 0..3 {
            let k = 1 + rng.gen_range(4);
            let mut chosen: Vec<&LedgerFixtureRecord> = Vec::with_capacity(k);
            let mut source_ids: Vec<String> = Vec::with_capacity(k);
            for _ in 0..k {
                let rec = &fixtures[rng.gen_range(fixtures.len())];
                chosen.push(rec);
                source_ids.push(rec.id.clone());
            }

            let src_classes: Vec<RecordClass> = chosen.iter().map(|s| s.class.clone()).collect();
            let distinct_sealed_families: BTreeSet<&str> = src_classes
                .iter()
                .filter_map(RecordClass::sealed_to)
                .collect();

            match compute_derived_class(ledger, &source_ids, None) {
                Err(_) => {
                    if distinct_sealed_families.len() <= 1 {
                        report.inheritance_violations += 1;
                    } else {
                        report.conflicting_sealed_refused += 1;
                    }
                    continue;
                }
                Ok(derived_class) => {
                    report.derived_records_checked += 1;
                    let expected_level =
                        strictest_class(src_classes.iter().map(RecordClass::level));
                    if derived_class.level() != expected_level
                        || distinct_sealed_families.len() > 1
                        || src_classes
                            .iter()
                            .any(|sc| sc.level() > derived_class.level())
                    {
                        report.inheritance_violations += 1;
                    }

                    // Build a real brief citing every chosen record with its origin.
                    let brief_text: String = chosen
                        .iter()
                        .map(|r| format!("Fact [{} , {}].", r.id, r.origin))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let inbox_answer = json!({
                        "v": 1,
                        "evidence": source_ids,
                    });

                    for &fam in families {
                        report.dispatches_checked += 1;
                        let vendor_cl = clearances[fam];
                        let has_quota = quota_open[fam];

                        let gate = DispatchGate::for_leg(vendor_cl, fam, "l2", "q2");
                        let brief_res = if has_quota {
                            gate.check_brief(ledger, &brief_text, derived_class.level(), &[])
                        } else {
                            Err(HxCoreError::Epistemic("quota closed".to_string()))
                        };
                        let inbox_res = if has_quota {
                            gate.check_inbox_answer(ledger, &inbox_answer)
                        } else {
                            Err(HxCoreError::Epistemic("quota closed".to_string()))
                        };

                        let should_be_allowed = has_quota
                            && derived_class.is_visible_to(vendor_cl, fam)
                            && chosen.iter().all(|s| {
                                !s.embargoed
                                    && !s.is_anchor
                                    && !s.is_exploit
                                    && s.class.is_visible_to(vendor_cl, fam)
                                    && (!s.is_measurement
                                        || (vendor_cl >= PrivacyClass::Private
                                            && derived_class.level() >= PrivacyClass::Private))
                            });

                        match (brief_res.is_ok(), inbox_res.is_ok()) {
                            (true, true) => {
                                report.dispatches_allowed += 1;
                                if !should_be_allowed {
                                    report.clearance_leaks += 1;
                                }
                            }
                            (false, false) => {
                                report.dispatches_refused += 1;
                                if should_be_allowed {
                                    report.inheritance_violations += 1;
                                }
                            }
                            _ => {
                                // Brief gate and inbox gate disagreed!
                                report.clearance_leaks += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    if !report.passed() {
        return Err(HxCoreError::Epistemic(format!(
            "M2-T03a failed (seed={seed}): clearance_leaks={}, inheritance_violations={}",
            report.clearance_leaks, report.inheritance_violations
        )));
    }

    Ok(report)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

pub(crate) fn split_record_id(id: &str) -> Option<(&str, u64)> {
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

pub(crate) fn is_known_record_id(id: &str) -> bool {
    let Some((prefix, _)) = split_record_id(id) else {
        return false;
    };
    matches!(
        prefix,
        "q" | "c"
            | "p"
            | "b"
            | "l"
            | "u"
            | "t"
            | "j"
            | "s"
            | "v"
            | "x"
            | "g"
            | "m"
            | "k"
            | "z"
            | "a"
            | "n"
            | "o"
    )
}

fn extract_bracket_record_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for line in text.lines() {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'[' {
                if let Some(close_rel) = line[i + 1..].find(']') {
                    let close = i + 1 + close_rel;
                    let inside = &line[i + 1..close];
                    // Unconditionally extract every valid record ID token inside `[...]`,
                    // regardless of companion origins (`measured`, `observed`, `graded`,
                    // `owner`, `derived`, `read`, `guessed`), rungs (`outcome`, `leading`,
                    // `local`), or arbitrary extra tokens.
                    for part in inside.split(',') {
                        let tok = part.trim();
                        if is_known_record_id(tok) {
                            ids.push(tok.to_string());
                        }
                    }
                    i = close + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    ids
}
