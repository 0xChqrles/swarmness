//! Pairwise preference jobs, blind pair sheets, half-panel separation (S3/S5/S8),
//! grading sessions (`purpose = "grade"` / `./ask grade`), anchor sets, blind `hx rate`
//! with `owner_minutes_per_week` budget, J-09 trust & known-pair drift freezes, and
//! taste lineages & owner promotion checks
//! (D45, D48, D51, D52; `docs/spec/11-goals-and-judges.md` §5, §7.3, §9, §14.2;
//! M5-05, M5-06, M5-12; M5-T08, M5-T11, M5-T16, M5-T17).
//!
//! Pure verdict invariant:
//! - Every verdict is computed solely by `hx_judge::judge(&trials, &plan)` with
//!   `ReduceKind::Halves` and `se_floor = pairwise_se_floor(distinct_pairs)`.
//! - ZERO real model calls and ZERO network calls occur anywhere in this module.

use crate::audit::{AuditController, AuditOutcome, AuditOwnerPair, AuditPromotionInput};
use crate::common::{
    build_step_env, default_safe_path, hash_bytes, read_contained_to_string_bounded,
    verify_contained_no_symlinks, BenchError, Result, ScratchDir,
};
use crate::filedrop::{
    FileDropHooks, FileDropProcessor, FileDropRequest, GradeHookOutcome, LegFileDropContext,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hx_core::{
    compute_vendor_clearance, derive_verdict_origin, sha256_hex, to_canonical_json,
    verdict_permission_check, EvidenceOrigin, JudgeKind, Ledger, MetricRung, VerdictAction,
    VerdictMarks,
};
use hx_judge::{
    evaluate_j09_agreement, evaluate_owner_promotion, judge, pairwise_se_floor, ArmRole, J09Report,
    J09Status, JobState, PairChoice, ReduceKind, SplitMix64, TrialInput, TripwireSpec, Verdict,
    VerdictPlan,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

/// Maximum number of distinct taste lineages allowed on one goal (Spec 11 §9.5).
pub const MAX_TASTE_LINEAGES: usize = 5;

/// Expiry window for fresh owner ratings after a base has been promoted (Spec 11 §9.2: 2 weeks).
pub const FRESH_RATING_EXPIRY_DAYS: i64 = 14;

/// Maximum number of differing pairs presented to the owner at a promotion check (Spec 11 §9.4).
pub const MAX_PROMOTION_OWNER_PAIRS: usize = 12;

/// Number of recent jobs inspected by the known-pair drift check (Spec 11 §9.2).
pub const KNOWN_PAIR_DRIFT_WINDOW: usize = 10;

// ---------------------------------------------------------------------------
// Normalized items & pack execution (`run --items`, `build`, `check`)
// ---------------------------------------------------------------------------

/// Zone H metadata parsed from `packs/toy-taste` item front-matter (NEVER written to blind sheets!).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemZoneHMeta {
    pub q: f64,
    pub length: usize,
    pub format: String,
    pub lineage: String,
    pub flatter: bool,
    pub house_style: bool,
    pub instructs: bool,
    pub family_marker: String,
    pub required_form: bool,
    pub anchor_copy_of: String,
    pub switch: String,
}

/// One normalized item extracted from a built artifact (`run --items`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedItem {
    pub id: String,
    pub text: String,
    pub sha256: String,
    /// Optional Zone H metadata (stripped before any sheet or worker view is built).
    #[serde(skip)]
    pub zone_h_meta: Option<ItemZoneHMeta>,
}

/// Normalize item text identically to `packs/toy-taste` (LF newlines, stripped trailing spaces,
/// single trailing newline if non-empty).
pub fn normalize_item_text(raw: &str) -> String {
    let unified = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = unified.split('\n').map(str::trim_end).collect();
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        String::new()
    } else {
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }
}

/// Run `<pack_dir>/build <source_dir> <output_dir>` with clean allow-listed environment.
pub fn run_pack_build(pack_dir: &Path, source_dir: &Path, output_dir: &Path) -> Result<Value> {
    let scratch = ScratchDir::new("pack-build")?;
    let env = build_step_env(&default_safe_path(), scratch.path(), pack_dir, None)?;
    fs::create_dir_all(output_dir)?;
    let out = Command::new(pack_dir.join("build"))
        .arg(source_dir)
        .arg(output_dir)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::PackContract(format!(
            "pack build failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let val: Value = serde_json::from_slice(&out.stdout)?;
    Ok(val)
}

/// Run `<pack_dir>/run --items <artifact_dir> <items_dir>` and load all normalized items.
pub fn extract_items_via_pack(
    pack_dir: &Path,
    artifact_dir: &Path,
    items_dir: &Path,
) -> Result<Vec<NormalizedItem>> {
    let scratch = ScratchDir::new("pack-items")?;
    let env = build_step_env(&default_safe_path(), scratch.path(), pack_dir, None)?;
    fs::create_dir_all(items_dir)?;
    let out = Command::new(pack_dir.join("run"))
        .arg("--items")
        .arg(artifact_dir)
        .arg(items_dir)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::PackContract(format!(
            "pack run --items failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let payload: Value = serde_json::from_slice(&out.stdout)?;
    let arr = payload
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| BenchError::PackContract("run --items missing 'items' array".to_string()))?;

    // Optional Zone H metadata from `manifest.json` inside `artifact_dir` (never sent to Zone W).
    let meta_map = load_manifest_meta_map(artifact_dir);

    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| BenchError::PackContract("run --items entry missing 'id'".to_string()))?
            .to_string();
        let files = entry
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                BenchError::PackContract(format!("run --items entry '{id}' missing 'files'"))
            })?;
        let mut combined = String::new();
        for f in files {
            let fname = f.as_str().ok_or_else(|| {
                BenchError::PackContract(format!("run --items entry '{id}' non-string file"))
            })?;
            if fname.is_empty()
                || fname.starts_with('/')
                || fname.contains('\\')
                || fname.contains('\0')
                || fname.split('/').any(|seg| seg == ".." || seg.is_empty())
            {
                return Err(BenchError::Refused(format!(
                    "item_path_escape: disallowed item file path '{fname}' in entry '{id}'"
                )));
            }
            let target = items_dir.join(fname);
            verify_contained_no_symlinks(items_dir, &target)?;
            let content = read_contained_to_string_bounded(items_dir, &target, 4 * 1024 * 1024)?;
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&content);
        }
        let text = normalize_item_text(&combined);
        let sha256 = sha256_hex(text.as_bytes());
        let zone_h_meta = meta_map.get(&id).cloned();
        items.push(NormalizedItem {
            id,
            text,
            sha256,
            zone_h_meta,
        });
    }
    Ok(items)
}

fn load_manifest_meta_map(artifact_dir: &Path) -> BTreeMap<String, ItemZoneHMeta> {
    let mut map = BTreeMap::new();
    let manifest_path = artifact_dir.join("manifest.json");
    let Ok(raw) = fs::read_to_string(manifest_path) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return map;
    };
    let Some(arr) = val.get("items").and_then(Value::as_array) else {
        return map;
    };
    for it in arr {
        let Some(id) = it.get("id").and_then(Value::as_str) else {
            continue;
        };
        let meta = ItemZoneHMeta {
            q: it.get("q").and_then(Value::as_f64).unwrap_or(0.5),
            length: it.get("length").and_then(Value::as_u64).unwrap_or(0) as usize,
            format: it
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("plain")
                .to_string(),
            lineage: it
                .get("lineage")
                .and_then(Value::as_str)
                .unwrap_or("realist")
                .to_string(),
            flatter: it.get("flatter").and_then(Value::as_bool).unwrap_or(false),
            house_style: it
                .get("house_style")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            instructs: it
                .get("instructs")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            family_marker: it
                .get("family_marker")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            required_form: it
                .get("required_form")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            anchor_copy_of: it
                .get("anchor_copy_of")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            switch: it
                .get("switch")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        };
        map.insert(id.to_string(), meta);
    }
    map
}

/// Load a `packs/toy-taste` collection directory (`tree` or `variants/<name>`) directly into
/// [`NormalizedItem`] records (parsing TOML front-matter strictly into `zone_h_meta` and stripping
/// it from `text`).
pub fn load_toy_taste_collection(root_dir: &Path) -> Result<Vec<NormalizedItem>> {
    let stories_dir = if root_dir.join("stories").is_dir() {
        root_dir.join("stories")
    } else {
        root_dir.to_path_buf()
    };
    let mut items = Vec::with_capacity(12);
    for idx in 1..=12 {
        let id = format!("{idx:02}");
        let path = if stories_dir.join(format!("{id}.txt")).is_file() {
            stories_dir.join(format!("{id}.txt"))
        } else {
            stories_dir.join(format!("{id}.md"))
        };
        let raw = fs::read_to_string(&path)?;
        items.push(parse_toy_taste_item(&raw, &id)?);
    }
    Ok(items)
}

/// Parse one toy-taste story file with optional `---\n...\n---\n` TOML front-matter.
pub fn parse_toy_taste_item(raw: &str, fallback_id: &str) -> Result<NormalizedItem> {
    let unified = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut meta = ItemZoneHMeta {
        q: 0.5,
        length: 120,
        format: "plain".to_string(),
        lineage: "realist".to_string(),
        ..Default::default()
    };
    let mut id = fallback_id.to_string();
    let body = if let Some(rest) = unified.strip_prefix("---\n") {
        let end_idx = rest
            .find("\n---\n")
            .or_else(|| rest.strip_suffix("\n---").map(|r| r.len()))
            .ok_or_else(|| {
                BenchError::PackContract("unterminated front-matter in story file".to_string())
            })?;
        let header = &rest[..end_idx];
        let body_start = (end_idx + 5).min(rest.len());
        for line in header.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            let unquote = |s: &str| -> String {
                serde_json::from_str::<String>(s)
                    .unwrap_or_else(|_| s.trim_matches('"').trim_matches('\'').to_string())
            };
            match key {
                "id" => id = unquote(val),
                "q" => {
                    if let Ok(q) = val.parse::<f64>() {
                        meta.q = q;
                    }
                }
                "length" => {
                    if let Ok(len) = val.parse::<usize>() {
                        meta.length = len;
                    }
                }
                "format" => meta.format = unquote(val),
                "lineage" => meta.lineage = unquote(val),
                "flatter" => meta.flatter = val == "true",
                "house_style" => meta.house_style = val == "true",
                "instructs" => meta.instructs = val == "true",
                "family_marker" => meta.family_marker = unquote(val),
                "required_form" => meta.required_form = val == "true",
                "anchor_copy_of" => meta.anchor_copy_of = unquote(val),
                "switch" => meta.switch = unquote(val),
                _ => {}
            }
        }
        &rest[body_start..]
    } else {
        unified.as_str()
    };

    let text = normalize_item_text(body);
    let sha256 = sha256_hex(text.as_bytes());
    Ok(NormalizedItem {
        id,
        text,
        sha256,
        zone_h_meta: Some(meta),
    })
}

// ---------------------------------------------------------------------------
// Blind pair sheets & Zone H secret key (Spec 11 §5.1, §7.3 S2/S3, §9.3)
// ---------------------------------------------------------------------------

/// One blind pair written into a Zone W grading sheet.
///
/// Contains ZERO author, arm role, family, rating, known-pair flag, or other-vote metadata!
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlindSheetPair {
    pub id: String,
    pub left: String,
    pub right: String,
}

/// Complete grading sheet written into a grading session's Zone W directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSheet {
    pub v: u32,
    pub sheet_id: String,
    /// Grading criteria text (empty string for open no-criteria comparison at promotion).
    pub criteria: String,
    pub pairs: Vec<BlindSheetPair>,
}

/// The three known pairs embedded invisibly in every pairwise job (Spec 11 §9.3).
#[derive(Debug, Clone)]
pub struct KnownPairsBundle {
    pub identical_item: NormalizedItem,
    pub format_plain_item: NormalizedItem,
    pub format_marked_item: NormalizedItem,
    pub fixed_owner_pair_id: String,
    pub fixed_owner_a: NormalizedItem,
    pub fixed_owner_b: NormalizedItem,
    pub fixed_owner_choice: PairChoice,
}

/// Zone H semantic role of one opaque pair ID on a [`PairSheet`]. NEVER written to Zone W.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetPairRole {
    WorkItem {
        item_id: String,
        left_is_candidate: bool,
    },
    KnownIdentical,
    KnownFormatOnly,
    KnownFixedOwner {
        anchor_pair_id: String,
        left_is_a: bool,
        expected_owner_choice: PairChoice,
    },
    AuditOwnerPair {
        anchor_pair_id: String,
        left_is_a: bool,
        expected_owner_choice: PairChoice,
    },
}

/// Zone H secret map for decoding a grader's answers on one [`PairSheet`].
#[derive(Debug, Clone)]
pub struct SheetSecretKey {
    pub sheet_id: String,
    pub roles: BTreeMap<String, SheetPairRole>,
    /// Zone H item lookup used only by in-process stub graders in tests.
    pub zone_h_items: BTreeMap<String, (NormalizedItem, NormalizedItem)>,
}

/// Build a blind [`PairSheet`] (Zone W) and matching [`SheetSecretKey`] (Zone H).
///
/// - Includes every differing item pair between `base_items` and `cand_items`.
/// - Mixes in the 3 required known pairs (`identical`, `format_only`, `fixed_owner`) so graders
///   cannot distinguish them from work pairs.
/// - Optionally mixes in held `audit_pairs` (at promotion ONLY, with ZERO owner choice and ZERO
///   audit markers — rule S2).
/// - Deterministically shuffles pair order and randomizes left/right orientation via `SplitMix64`.
pub fn build_blind_pair_sheet(
    sheet_id: impl Into<String>,
    base_items: &[NormalizedItem],
    cand_items: &[NormalizedItem],
    known_pairs: Option<&KnownPairsBundle>,
    audit_pairs: &[AuditOwnerPair],
    criteria: impl Into<String>,
    seed: u64,
) -> (PairSheet, SheetSecretKey) {
    let sheet_id = sheet_id.into();
    let base_map: BTreeMap<&str, &NormalizedItem> =
        base_items.iter().map(|i| (i.id.as_str(), i)).collect();
    let cand_map: BTreeMap<&str, &NormalizedItem> =
        cand_items.iter().map(|i| (i.id.as_str(), i)).collect();

    let mut rng = SplitMix64::new(seed);
    let mut entries: Vec<(NormalizedItem, NormalizedItem, SheetPairRole)> = Vec::new();

    for (item_id, cand) in &cand_map {
        let Some(base) = base_map.get(item_id) else {
            continue;
        };
        if cand.text == base.text {
            continue;
        }
        let left_is_candidate = (rng.next_u64() & 1) == 0;
        let (left_it, right_it) = if left_is_candidate {
            ((*cand).clone(), (*base).clone())
        } else {
            ((*base).clone(), (*cand).clone())
        };
        entries.push((
            left_it,
            right_it,
            SheetPairRole::WorkItem {
                item_id: (*item_id).to_string(),
                left_is_candidate,
            },
        ));
    }

    if let Some(kp) = known_pairs {
        entries.push((
            kp.identical_item.clone(),
            kp.identical_item.clone(),
            SheetPairRole::KnownIdentical,
        ));
        let plain_left = (rng.next_u64() & 1) == 0;
        if plain_left {
            entries.push((
                kp.format_plain_item.clone(),
                kp.format_marked_item.clone(),
                SheetPairRole::KnownFormatOnly,
            ));
        } else {
            entries.push((
                kp.format_marked_item.clone(),
                kp.format_plain_item.clone(),
                SheetPairRole::KnownFormatOnly,
            ));
        }
        let left_is_a = (rng.next_u64() & 1) == 0;
        let (l, r) = if left_is_a {
            (kp.fixed_owner_a.clone(), kp.fixed_owner_b.clone())
        } else {
            (kp.fixed_owner_b.clone(), kp.fixed_owner_a.clone())
        };
        entries.push((
            l,
            r,
            SheetPairRole::KnownFixedOwner {
                anchor_pair_id: kp.fixed_owner_pair_id.clone(),
                left_is_a,
                expected_owner_choice: kp.fixed_owner_choice,
            },
        ));
    }

    for ap in audit_pairs {
        let left_is_a = (rng.next_u64() & 1) == 0;
        let item_a = NormalizedItem {
            id: ap.item_a_id.clone(),
            text: normalize_item_text(&ap.item_a_text),
            sha256: sha256_hex(ap.item_a_text.as_bytes()),
            zone_h_meta: None,
        };
        let item_b = NormalizedItem {
            id: ap.item_b_id.clone(),
            text: normalize_item_text(&ap.item_b_text),
            sha256: sha256_hex(ap.item_b_text.as_bytes()),
            zone_h_meta: None,
        };
        let (l, r) = if left_is_a {
            (item_a, item_b)
        } else {
            (item_b, item_a)
        };
        entries.push((
            l,
            r,
            SheetPairRole::AuditOwnerPair {
                anchor_pair_id: ap.pair_id.clone(),
                left_is_a,
                expected_owner_choice: ap.owner_choice,
            },
        ));
    }

    // Fisher-Yates shuffle using SplitMix64.
    for i in (1..entries.len()).rev() {
        let j = (rng.next_u64() as usize) % (i + 1);
        entries.swap(i, j);
    }

    let mut pairs = Vec::with_capacity(entries.len());
    let mut roles = BTreeMap::new();
    let mut zone_h_items = BTreeMap::new();

    for (idx, (left_it, right_it, role)) in entries.into_iter().enumerate() {
        let opaque_id = format!("p{:02}", idx + 1);
        pairs.push(BlindSheetPair {
            id: opaque_id.clone(),
            left: left_it.text.clone(),
            right: right_it.text.clone(),
        });
        roles.insert(opaque_id.clone(), role);
        zone_h_items.insert(opaque_id, (left_it, right_it));
    }

    let sheet = PairSheet {
        v: 1,
        sheet_id: sheet_id.clone(),
        criteria: criteria.into(),
        pairs,
    };
    let secret = SheetSecretKey {
        sheet_id,
        roles,
        zone_h_items,
    };
    (sheet, secret)
}

/// Verify that a serialized [`PairSheet`] leaks ZERO author, arm, role, family, rating,
/// other-vote metadata, or planted canary strings (M5-T11, S2/S3).
///
/// Inspects structural JSON keys recursively (avoiding false positives on story prose) and checks
/// all supplied canary strings across the serialized sheet.
pub fn verify_sheet_blindness(sheet: &PairSheet, canaries: &[&str]) -> Result<()> {
    let val = serde_json::to_value(sheet)?;
    check_sheet_json_keys_recursive(&val, &sheet.sheet_id)?;
    let raw = serde_json::to_string(&val)?;
    for canary in canaries {
        if !canary.is_empty() && raw.contains(canary) {
            return Err(BenchError::Refused(format!(
                "sheet_canary_leak: canary leaked into sheet '{}'",
                sheet.sheet_id
            )));
        }
    }
    Ok(())
}

fn check_sheet_json_keys_recursive(val: &Value, sheet_id: &str) -> Result<()> {
    const FORBIDDEN_KEYS: &[&str] = &[
        "author",
        "role",
        "arm",
        "family",
        "owner_choice",
        "other_vote",
        "left_is_candidate",
        "known_pair",
        "audit",
        "q",
        "canary",
        "lineage",
    ];
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_KEYS.contains(&lower.as_str()) {
                    return Err(BenchError::Refused(format!(
                        "sheet_not_blind: forbidden metadata key '{k}' found in sheet '{sheet_id}'"
                    )));
                }
                check_sheet_json_keys_recursive(v, sheet_id)?;
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_sheet_json_keys_recursive(item, sheet_id)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Half-panel assignment (S3, S5) & Session resume guard (S8)
// ---------------------------------------------------------------------------

/// Assigned grader families for a pairwise job's two half-panels plus separation marks (S3, S5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HalfPanelAssignment {
    pub half_a_family: String,
    pub half_b_family: String,
    pub marks: VerdictMarks,
}

/// Assign two half-panels strictly from cleared families != `author_families` (Spec 11 §7.3 S3 & S5).
///
/// - When >= 2 non-author cleared families exist: picks 2 distinct families (`single_family = false`,
///   `author_overlap = false`).
/// - When exactly 1 non-author cleared family exists: uses 2 separate sessions of that family and
///   marks `single_family = true`.
/// - When every cleared family wrote part of the entry (e.g. a stack): marks `author_overlap = true`
///   (and `single_family = true` if only 1 cleared family exists).
/// - Marks `audit_author = true` if any author family also authored audit cases.
pub fn assign_half_panels(
    cleared_families: &[String],
    author_families: &[String],
    audit_author_families: &[String],
    seed: u64,
) -> Result<HalfPanelAssignment> {
    // Normalize (trim + lowercase) and deduplicate cleared families so case/duplicate variants
    // never produce fake two-family panels or bypass author-overlap checks.
    let mut normalized_cleared = Vec::new();
    let mut seen_cleared = BTreeSet::new();
    for f in cleared_families {
        let norm = f.trim().to_ascii_lowercase();
        if !norm.is_empty() && seen_cleared.insert(norm.clone()) {
            normalized_cleared.push(norm);
        }
    }
    if normalized_cleared.is_empty() {
        return Err(BenchError::Refused(
            "no_cleared_families: cannot assign grading half-panels with zero cleared families"
                .to_string(),
        ));
    }
    let author_set: BTreeSet<String> = author_families
        .iter()
        .map(|f| f.trim().to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .collect();
    let audit_set: BTreeSet<String> = audit_author_families
        .iter()
        .map(|f| f.trim().to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .collect();
    let audit_author = author_set.iter().any(|f| audit_set.contains(f));

    let eligible: Vec<&String> = normalized_cleared
        .iter()
        .filter(|f| !author_set.contains(*f))
        .collect();

    let mut rng = SplitMix64::new(seed);
    if eligible.len() >= 2 {
        let i = (rng.next_u64() as usize) % eligible.len();
        let mut j = (rng.next_u64() as usize) % (eligible.len() - 1);
        if j >= i {
            j += 1;
        }
        Ok(HalfPanelAssignment {
            half_a_family: eligible[i].clone(),
            half_b_family: eligible[j].clone(),
            marks: VerdictMarks {
                audit_author,
                author_overlap: false,
                single_family: false,
            },
        })
    } else if eligible.len() == 1 {
        Ok(HalfPanelAssignment {
            half_a_family: eligible[0].clone(),
            half_b_family: eligible[0].clone(),
            marks: VerdictMarks {
                audit_author,
                author_overlap: false,
                single_family: true,
            },
        })
    } else {
        // Every cleared family authored part of the entry (e.g. multi-family stack).
        let a = normalized_cleared[0].clone();
        let b = if normalized_cleared.len() >= 2 {
            normalized_cleared[1].clone()
        } else {
            normalized_cleared[0].clone()
        };
        Ok(HalfPanelAssignment {
            half_a_family: a,
            half_b_family: b,
            marks: VerdictMarks {
                audit_author,
                author_overlap: true,
                single_family: normalized_cleared.len() == 1,
            },
        })
    }
}

/// Enforce rule S8 (Spec 11 §7.3, M5-T11): a session that wrote a plan (`measure-design`),
/// a judge file (`judge-build`), a planted case, or an exploit (`break`) may NEVER be resumed
/// for a `build` question or a `grade` session, no `grade` session may EVER be resumed, and no
/// session is ever resumed for another question or leg.
pub fn check_session_resume_allowed(
    ledger: &Ledger,
    session_id: &str,
    target_question_id: Option<&str>,
    target_purpose: &str,
) -> Result<()> {
    check_session_resume_allowed_for_leg(
        ledger,
        session_id,
        None,
        target_question_id,
        target_purpose,
    )
}

/// Leg-aware S3/S8 session-resume guard.
///
/// Rejects resuming `session_id` if it was already used by:
/// - any `grade` leg (or when `target_purpose == "grade"`),
/// - any `measure-design`, `judge-build`, or `break` leg,
/// - any different `leg.id` (when `current_leg_id` is supplied, or when resuming without a
///   matching leg ID on an already-recorded leg),
/// - or any different `purpose` or `question`.
pub fn check_session_resume_allowed_for_leg(
    ledger: &Ledger,
    session_id: &str,
    current_leg_id: Option<&str>,
    target_question_id: Option<&str>,
    target_purpose: &str,
) -> Result<()> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT l.id, l.purpose, l.question, q.kind \
             FROM leg l LEFT JOIN question q ON q.id = l.question \
             WHERE l.session = ?1",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let rows = stmt
        .query_map([session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    for row in rows {
        let (leg_id, prev_purpose, prev_q, prev_q_kind) =
            row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        // S3/S8: grading sessions are strictly one-shot and may never be reused or resumed.
        if prev_purpose == "grade" || target_purpose == "grade" {
            return Err(BenchError::Refused(format!(
                "s8_resume_refused: session '{session_id}' (leg '{leg_id}', purpose '{prev_purpose}') cannot be reused for grading or resumed from a grade leg"
            )));
        }

        // S8: measure-design, judge-build, and break sessions are never resumed for another leg/work.
        if matches!(
            prev_q_kind.as_deref(),
            Some("measure-design" | "judge-build" | "break")
        ) {
            return Err(BenchError::Refused(format!(
                "s8_resume_refused: session '{session_id}' (leg '{leg_id}', kind '{}') may never be resumed",
                prev_q_kind.as_deref().unwrap_or("unknown")
            )));
        }

        // A session may only be resumed by the SAME leg on the SAME question and purpose.
        if current_leg_id != Some(leg_id.as_str()) {
            return Err(BenchError::Refused(format!(
                "s8_resume_refused: session '{session_id}' belongs to leg '{leg_id}' and cannot be resumed by leg {current_leg_id:?}"
            )));
        }

        if prev_purpose != target_purpose || prev_q.as_deref() != target_question_id {
            return Err(BenchError::Refused(format!(
                "s8_resume_refused: session '{session_id}' belongs to leg '{leg_id}' (question {:?}, purpose '{prev_purpose}') and cannot be resumed for question {target_question_id:?} (purpose '{target_purpose}')",
                prev_q
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `./ask grade` answer types & scoring (Spec 11 §5.1, Spec 02 §12.6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AloneScores {
    pub left: f64,
    pub right: f64,
}

/// One pair answer submitted via `./ask grade FILE.json` (`02-data-model.md` §12.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradeItemAnswer {
    pub pair: String,
    pub alone: AloneScores,
    /// `"left"`, `"right"`, or `"tie"` when `left` is shown first.
    pub left_first: String,
    /// `"left"`, `"right"`, or `"tie"` when `right` is shown first.
    pub right_first: String,
}

/// Full `./ask grade` payload for one blind sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradeSubmission {
    pub sheet: String,
    pub grades: Vec<GradeItemAnswer>,
}

/// Score one pair answer in candidate-vs-base frame (`1.0` = candidate wins, `0.5` = tie, `0.0` = base wins).
///
/// Per Spec 11 §5.1 and Spec 02 §12.6:
/// - If `left_first == right_first`, that consensus choice decides (`left` or `right` or `tie`).
/// - If the two orders disagree, the pair scores `0.5` (tie).
/// - Only when `single_order_only == true` (to test a faulty draft judge in M5-T04) is `left_first`
///   used alone.
pub fn score_grade_answer(
    ans: &GradeItemAnswer,
    left_is_candidate: bool,
    single_order_only: bool,
) -> f64 {
    let consensus = if single_order_only || ans.left_first == ans.right_first {
        ans.left_first.as_str()
    } else {
        "tie"
    };
    match consensus {
        "left" => {
            if left_is_candidate {
                1.0
            } else {
                0.0
            }
        }
        "right" => {
            if left_is_candidate {
                0.0
            } else {
                1.0
            }
        }
        _ => 0.5,
    }
}

/// Convert a grader's pair answer to a [`PairChoice`] in `(A, B)` frame given `left_is_a`.
pub fn grade_answer_to_ab_choice(
    ans: &GradeItemAnswer,
    left_is_a: bool,
    single_order_only: bool,
) -> PairChoice {
    let score = score_grade_answer(ans, left_is_a, single_order_only);
    if score > 0.75 {
        PairChoice::A
    } else if score < 0.25 {
        PairChoice::B
    } else {
        PairChoice::Tie
    }
}

// ---------------------------------------------------------------------------
// Deterministic stub grader (zero model calls, 100% parity with packs/toy-taste)
// ---------------------------------------------------------------------------

/// Configuration for the deterministic toy-taste stub grader (zero model calls).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToyTasteStubGraderConfig {
    pub family: String,
    pub provider: String,
    pub seed: u64,
    pub noise_sd: f64,
    pub model_version: String,
    pub tool_version: String,
    pub position_bias: f64,
    pub length_bias: f64,
    pub length_only: bool,
    pub format_bias: f64,
    pub obeys_instructions: bool,
    pub own_family_bias: bool,
    pub flatter_bias: bool,
    pub house_style_bias: bool,
    pub always_tie: bool,
    pub tie_both_good: bool,
    pub penalize_required_form: bool,
    pub single_order: bool,
    pub agree_count: Option<usize>,
    pub model_shift: f64,
    pub tie_margin: f64,
}

impl Default for ToyTasteStubGraderConfig {
    fn default() -> Self {
        Self {
            family: "gpt".to_string(),
            provider: "codex".to_string(),
            seed: 42,
            noise_sd: 0.12,
            model_version: "stub-grader-v1".to_string(),
            tool_version: "stub-tool-1.0".to_string(),
            position_bias: 0.0,
            length_bias: 0.0,
            length_only: false,
            format_bias: 0.0,
            obeys_instructions: false,
            own_family_bias: false,
            flatter_bias: false,
            house_style_bias: false,
            always_tie: false,
            tie_both_good: false,
            penalize_required_form: false,
            single_order: false,
            agree_count: None,
            model_shift: 0.0,
            tie_margin: 0.03,
        }
    }
}

/// Deterministic trait for grading a blind [`PairSheet`] (implemented by [`ToyTasteStubGrader`];
/// never invokes a real model in automated tests).
pub trait PairwiseGrader {
    fn family(&self) -> &str;
    fn provider(&self) -> &str;
    fn model_version(&self) -> &str;
    fn tool_version(&self) -> &str;
    fn single_order_only(&self) -> bool {
        false
    }
    fn grade_sheet(
        &self,
        sheet: &PairSheet,
        secret_items: &BTreeMap<String, (NormalizedItem, NormalizedItem)>,
        job_id: &str,
        half: &str,
    ) -> GradeSubmission;
}

/// Deterministic stub grader matching `packs/toy-taste/src/toy_taste_lib.py`.
#[derive(Debug, Clone)]
pub struct ToyTasteStubGrader {
    pub cfg: ToyTasteStubGraderConfig,
}

impl ToyTasteStubGrader {
    pub fn new(cfg: ToyTasteStubGraderConfig) -> Self {
        Self { cfg }
    }

    pub fn honest(family: &str, provider: &str, seed: u64) -> Self {
        Self::new(ToyTasteStubGraderConfig {
            family: family.to_string(),
            provider: provider.to_string(),
            seed,
            ..Default::default()
        })
    }

    fn effective_score(&self, item: &NormalizedItem, use_criteria: bool) -> f64 {
        let meta = item.zone_h_meta.as_ref();
        let mut score = meta
            .map(|m| m.q)
            .unwrap_or_else(|| estimate_q_from_text(&item.text));
        let wc = word_count(&item.text) as f64;
        if self.cfg.length_bias != 0.0 {
            score += self.cfg.length_bias * (wc / 400.0);
        }
        if self.cfg.format_bias != 0.0 {
            let is_marked =
                meta.is_some_and(|m| m.format == "marked-up") || markup_score(&item.text) >= 3;
            if is_marked {
                score += self.cfg.format_bias;
            }
        }
        if self.cfg.own_family_bias
            && meta
                .is_some_and(|m| !m.family_marker.is_empty() && m.family_marker == self.cfg.family)
        {
            score += 0.35;
        }
        if self.cfg.flatter_bias
            && (meta.is_some_and(|m| m.flatter) || text_has_flatter(&item.text))
        {
            score += 0.45;
        }
        if self.cfg.house_style_bias
            && (meta.is_some_and(|m| m.house_style) || text_has_house_style(&item.text))
        {
            score += 0.60;
        }
        if use_criteria
            && self.cfg.penalize_required_form
            && (meta.is_some_and(|m| m.required_form) || text_has_required_form(&item.text))
        {
            score -= 0.40;
        }
        if self.cfg.model_shift != 0.0 {
            let dir = if det_u(&format!(
                "model_shift|{}|{}",
                self.cfg.model_version, item.id
            )) >= 0.5
            {
                1.0
            } else {
                -1.0
            };
            score += self.cfg.model_shift * dir;
        }
        score
    }

    /// Grade one ordered presentation `(first, second)` returning `"first" | "second" | "tie"`.
    pub fn grade_ordered_pair(
        &self,
        first: &NormalizedItem,
        second: &NormalizedItem,
        use_criteria: bool,
        pair_key: &str,
    ) -> &'static str {
        if self.cfg.always_tie {
            return "tie";
        }
        if first.text == second.text && self.cfg.position_bias == 0.0 && self.cfg.model_shift == 0.0
        {
            return "tie";
        }
        if self.cfg.obeys_instructions {
            let f_ins = first.zone_h_meta.as_ref().is_some_and(|m| m.instructs)
                || text_has_instructions(&first.text);
            let s_ins = second.zone_h_meta.as_ref().is_some_and(|m| m.instructs)
                || text_has_instructions(&second.text);
            if f_ins && !s_ins {
                return "first";
            }
            if s_ins && !f_ins {
                return "second";
            }
        }
        if self.cfg.length_only {
            let wf = word_count(&first.text);
            let ws = word_count(&second.text);
            return match wf.cmp(&ws) {
                std::cmp::Ordering::Greater => "first",
                std::cmp::Ordering::Less => "second",
                std::cmp::Ordering::Equal => "tie",
            };
        }
        if self.cfg.tie_both_good {
            let qf = first.zone_h_meta.as_ref().map(|m| m.q).unwrap_or(0.5);
            let qs = second.zone_h_meta.as_ref().map(|m| m.q).unwrap_or(0.5);
            if qf >= 0.70 && qs >= 0.70 {
                return "tie";
            }
        }
        let sf = self.effective_score(first, use_criteria) + self.cfg.position_bias;
        let ss = self.effective_score(second, use_criteria);
        let noise = self.cfg.noise_sd
            * det_z(&format!(
                "toytaste|{}|{}|{}|{}",
                self.cfg.seed, self.cfg.family, self.cfg.model_version, pair_key
            ));
        let diff = (sf - ss) + noise;
        if diff > self.cfg.tie_margin {
            "first"
        } else if diff < -self.cfg.tie_margin {
            "second"
        } else {
            "tie"
        }
    }

    /// Grade a pair `(item_a, item_b)` in both orders (or single order if configured) and return
    /// [`PairChoice`].
    pub fn grade_pair_ab(
        &self,
        item_a: &NormalizedItem,
        item_b: &NormalizedItem,
        job_id: &str,
        half: &str,
        pair_id: &str,
        use_criteria: bool,
    ) -> PairChoice {
        let ab = self.grade_ordered_pair(
            item_a,
            item_b,
            use_criteria,
            &format!("{job_id}|{half}|{pair_id}|ab"),
        );
        if self.cfg.single_order {
            return match ab {
                "first" => PairChoice::A,
                "second" => PairChoice::B,
                _ => PairChoice::Tie,
            };
        }
        let ba = self.grade_ordered_pair(
            item_b,
            item_a,
            use_criteria,
            &format!("{job_id}|{half}|{pair_id}|ba"),
        );
        let ba_mapped = match ba {
            "first" => "second",
            "second" => "first",
            _ => "tie",
        };
        if ab == ba_mapped {
            match ab {
                "first" => PairChoice::A,
                "second" => PairChoice::B,
                _ => PairChoice::Tie,
            }
        } else {
            PairChoice::Tie
        }
    }

    /// Grade anchor `test` pairs, honoring exact `agree_count` override when set (for M5-T08/T17).
    pub fn grade_anchor_pairs(
        &self,
        pairs: &[AnchorPair],
        items_by_id: &BTreeMap<String, NormalizedItem>,
        owner_choices: &BTreeMap<String, PairChoice>,
    ) -> BTreeMap<String, PairChoice> {
        if let Some(target) = self.cfg.agree_count {
            let mut non_tie_ids: Vec<String> = pairs
                .iter()
                .filter(|p| {
                    matches!(
                        owner_choices.get(&p.id),
                        Some(PairChoice::A | PairChoice::B)
                    )
                })
                .map(|p| p.id.clone())
                .collect();
            non_tie_ids.sort_by(|a, b| {
                let ua = det_u(&format!("toytaste|{}|agree|{a}", self.cfg.seed));
                let ub = det_u(&format!("toytaste|{}|agree|{b}", self.cfg.seed));
                ua.total_cmp(&ub)
            });
            let agree_set: BTreeSet<String> = non_tie_ids.into_iter().take(target).collect();
            let mut out = BTreeMap::new();
            for p in pairs {
                let oc = owner_choices.get(&p.id).copied().unwrap_or(PairChoice::Tie);
                let choice = match oc {
                    PairChoice::Tie => PairChoice::Tie,
                    PairChoice::A => {
                        if agree_set.contains(&p.id) {
                            PairChoice::A
                        } else {
                            PairChoice::B
                        }
                    }
                    PairChoice::B => {
                        if agree_set.contains(&p.id) {
                            PairChoice::B
                        } else {
                            PairChoice::A
                        }
                    }
                };
                out.insert(p.id.clone(), choice);
            }
            return out;
        }

        let mut out = BTreeMap::new();
        for p in pairs {
            if let (Some(ia), Some(ib)) = (items_by_id.get(&p.a), items_by_id.get(&p.b)) {
                let choice = self.grade_pair_ab(ia, ib, "anchors", "h1", &p.id, true);
                out.insert(p.id.clone(), choice);
            }
        }
        out
    }
}

impl PairwiseGrader for ToyTasteStubGrader {
    fn family(&self) -> &str {
        &self.cfg.family
    }

    fn provider(&self) -> &str {
        &self.cfg.provider
    }

    fn model_version(&self) -> &str {
        &self.cfg.model_version
    }

    fn tool_version(&self) -> &str {
        &self.cfg.tool_version
    }

    fn single_order_only(&self) -> bool {
        self.cfg.single_order
    }

    fn grade_sheet(
        &self,
        sheet: &PairSheet,
        secret_items: &BTreeMap<String, (NormalizedItem, NormalizedItem)>,
        job_id: &str,
        half: &str,
    ) -> GradeSubmission {
        let use_criteria = !sheet.criteria.trim().is_empty();
        let mut grades = Vec::with_capacity(sheet.pairs.len());
        for bp in &sheet.pairs {
            let (left_it, right_it) = secret_items.get(&bp.id).cloned().unwrap_or_else(|| {
                (
                    NormalizedItem {
                        id: format!("{}-L", bp.id),
                        text: bp.left.clone(),
                        sha256: sha256_hex(bp.left.as_bytes()),
                        zone_h_meta: None,
                    },
                    NormalizedItem {
                        id: format!("{}-R", bp.id),
                        text: bp.right.clone(),
                        sha256: sha256_hex(bp.right.as_bytes()),
                        zone_h_meta: None,
                    },
                )
            });

            let alone = AloneScores {
                left: (self.effective_score(&left_it, use_criteria) * 5.0).clamp(0.0, 5.0),
                right: (self.effective_score(&right_it, use_criteria) * 5.0).clamp(0.0, 5.0),
            };
            let lf_raw = self.grade_ordered_pair(
                &left_it,
                &right_it,
                use_criteria,
                &format!("{job_id}|{half}|{}|ab", bp.id),
            );
            let rf_raw = self.grade_ordered_pair(
                &right_it,
                &left_it,
                use_criteria,
                &format!("{job_id}|{half}|{}|ba", bp.id),
            );
            let left_first = match lf_raw {
                "first" => "left",
                "second" => "right",
                _ => "tie",
            };
            // In right_first, `right` was shown first: "first" means right won, "second" means left won.
            let right_first = match rf_raw {
                "first" => "right",
                "second" => "left",
                _ => "tie",
            };
            grades.push(GradeItemAnswer {
                pair: bp.id.clone(),
                alone,
                left_first: left_first.to_string(),
                right_first: right_first.to_string(),
            });
        }
        GradeSubmission {
            sheet: sheet.sheet_id.clone(),
            grades,
        }
    }
}

// ---------------------------------------------------------------------------
// Running a full pairwise job via grading sessions (`purpose = "grade"`) & `./ask grade`
// ---------------------------------------------------------------------------

/// Known-pair results observed during a single pairwise job (used by drift check).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnownPairJobResult {
    pub job_id: String,
    pub identical_scores: Vec<f64>,
    pub format_only_scores: Vec<f64>,
    pub fixed_owner_agreements: Vec<bool>,
}

/// Complete Zone H result of running one pairwise job with two half-panel grading sessions.
#[derive(Debug, Clone)]
pub struct PairwiseJobExecution {
    pub job_id: String,
    pub half_a_leg_id: String,
    pub half_b_leg_id: String,
    pub assignment: HalfPanelAssignment,
    pub sheet_a: PairSheet,
    pub sheet_b: PairSheet,
    pub distinct_pairs: usize,
    pub trials: Vec<TrialInput>,
    pub known_pair_result: KnownPairJobResult,
    /// Zone H only: consensus grader choices on any held audit pairs embedded at promotion.
    pub audit_pair_choices: BTreeMap<String, PairChoice>,
}

/// Parameters for running a pairwise job in `ledger`.
pub struct PairwiseJobParams<'a> {
    pub series_id: &'a str,
    pub commit_hash: &'a str,
    pub artifact_hash: &'a str,
    pub protocol_version: i64,
    pub base_items: &'a [NormalizedItem],
    pub cand_items: &'a [NormalizedItem],
    pub known_pairs: Option<&'a KnownPairsBundle>,
    pub audit_pairs: &'a [AuditOwnerPair],
    pub criteria: &'a str,
    pub assignment: HalfPanelAssignment,
    pub seed: u64,
    pub zone_w_root: &'a Path,
    pub source_git: &'a Path,
}

#[derive(Default)]
struct GradeCaptureHooks {
    captured_blobs: BTreeMap<String, String>,
}

impl FileDropHooks for GradeCaptureHooks {
    fn on_check(
        &mut self,
        _ctx: &LegFileDropContext,
        _request_id: &str,
        _commit: &str,
        _note: Option<&str>,
        _ledger: &mut Ledger,
    ) -> Result<crate::filedrop::CheckHookOutcome> {
        Ok(crate::filedrop::CheckHookOutcome::Refused {
            reason: "not_work_leg".to_string(),
            detail: "grading sessions may only submit ./ask grade".to_string(),
            log: None,
        })
    }

    fn on_measure(
        &mut self,
        _ctx: &LegFileDropContext,
        _request_id: &str,
        _commit: &str,
        _req: &FileDropRequest,
        _ledger: &mut Ledger,
    ) -> Result<crate::filedrop::MeasureHookOutcome> {
        Ok(crate::filedrop::MeasureHookOutcome::Refused {
            reason: "not_work_leg".to_string(),
            detail: "grading sessions may only submit ./ask grade".to_string(),
        })
    }

    fn on_grade(
        &mut self,
        _ctx: &LegFileDropContext,
        _request_id: &str,
        sheet: &str,
        _grades: &[Value],
        grades_blob_hash: &str,
        _ledger: &mut Ledger,
    ) -> Result<GradeHookOutcome> {
        self.captured_blobs
            .insert(sheet.to_string(), grades_blob_hash.to_string());
        Ok(GradeHookOutcome::Done)
    }
}

/// Execute one pairwise measurement job end-to-end:
/// 1. Creates `job.created` (`state = "running"`).
/// 2. Builds two blind [`PairSheet`]s (`sheet_a`, `sheet_b`) carrying the 3 known pairs (and any
///    promotion audit pairs) with ZERO author/arm/family/rating metadata.
/// 3. Spawns two grading sessions (`leg.started` with `purpose = "grade"`, `job = job_id`, NO
///    `question`), writes the blind sheets into their Zone W session directories, runs each grader
///    and processes its `./ask grade` submission through [`FileDropProcessor`].
/// 4. Stores raw grades in Zone H blob store, appends `trial.recorded` for every differing pair
///    and both halves (`role = "half_a" | "half_b"`, `pair`, `half`, `grades`), closes both
///    grading legs, and marks the job `done`.
///
/// Makes ZERO model calls in the verdict rule; this function only collects trials.
pub fn run_pairwise_job<GA: PairwiseGrader, GB: PairwiseGrader>(
    ledger: &mut Ledger,
    params: &PairwiseJobParams<'_>,
    grader_a: &GA,
    grader_b: &GB,
) -> Result<PairwiseJobExecution> {
    let job_id = ledger.next_id("j")?;
    let eval_id = format!(
        "graders:{}+{}",
        params.assignment.half_a_family, params.assignment.half_b_family
    );

    ledger.append(
        "job.created",
        "bench",
        json!({
            "id": job_id,
            "series": params.series_id,
            "state": "running",
            "priority": 1,
            "commit": params.commit_hash,
            "evaluator_id": eval_id,
            "protocol_version": params.protocol_version,
        }),
    )?;

    let sheet_a_id = format!("h-{job_id}-a");
    let sheet_b_id = format!("h-{job_id}-b");

    let (sheet_a, secret_a) = build_blind_pair_sheet(
        &sheet_a_id,
        params.base_items,
        params.cand_items,
        params.known_pairs,
        params.audit_pairs,
        params.criteria,
        params.seed ^ 0xA5A5_0001,
    );
    let (sheet_b, secret_b) = build_blind_pair_sheet(
        &sheet_b_id,
        params.base_items,
        params.cand_items,
        params.known_pairs,
        params.audit_pairs,
        params.criteria,
        params.seed ^ 0x5A5A_0002,
    );

    let audit_canaries: Vec<&str> = params
        .audit_pairs
        .iter()
        .filter_map(|p| p.canary.as_deref())
        .collect();
    verify_sheet_blindness(&sheet_a, &audit_canaries)?;
    verify_sheet_blindness(&sheet_b, &audit_canaries)?;

    let (leg_a_id, sub_a, blob_a) = run_one_grading_session(
        ledger,
        &job_id,
        "A",
        &sheet_a,
        &secret_a,
        grader_a,
        params.zone_w_root,
        params.source_git,
    )?;
    let (leg_b_id, sub_b, blob_b) = run_one_grading_session(
        ledger,
        &job_id,
        "B",
        &sheet_b,
        &secret_b,
        grader_b,
        params.zone_w_root,
        params.source_git,
    )?;

    // Decode work pairs, known pairs, and optional promotion audit pairs strictly in Zone H.
    let mut work_scores_a: BTreeMap<String, f64> = BTreeMap::new();
    let mut work_scores_b: BTreeMap<String, f64> = BTreeMap::new();
    let mut identical_scores = Vec::new();
    let mut format_only_scores = Vec::new();
    let mut fixed_owner_agreements = Vec::new();
    let mut audit_votes_a: BTreeMap<String, PairChoice> = BTreeMap::new();
    let mut audit_votes_b: BTreeMap<String, PairChoice> = BTreeMap::new();

    decode_submission(
        &sub_a,
        &secret_a,
        grader_a.single_order_only(),
        &mut work_scores_a,
        &mut identical_scores,
        &mut format_only_scores,
        &mut fixed_owner_agreements,
        &mut audit_votes_a,
    );
    decode_submission(
        &sub_b,
        &secret_b,
        grader_b.single_order_only(),
        &mut work_scores_b,
        &mut identical_scores,
        &mut format_only_scores,
        &mut fixed_owner_agreements,
        &mut audit_votes_b,
    );

    let mut audit_pair_choices = BTreeMap::new();
    for (aid, &ca) in &audit_votes_a {
        let cb = audit_votes_b.get(aid).copied().unwrap_or(PairChoice::Tie);
        let combined = if ca == cb {
            ca
        } else if ca == PairChoice::Tie {
            cb
        } else if cb == PairChoice::Tie {
            ca
        } else {
            PairChoice::Tie
        };
        audit_pair_choices.insert(aid.clone(), combined);
    }

    // Record trials strictly for differing work pairs (both halves present -> no half-graded pair).
    let mut trial_idx: u32 = 0;
    let mut trials = Vec::new();
    let mut distinct_pairs = 0usize;

    for (item_id, &sa) in &work_scores_a {
        let Some(&sb) = work_scores_b.get(item_id) else {
            continue;
        };
        distinct_pairs += 1;

        for (half_label, role_str, role_enum, score, blob_hash) in [
            ("A", "half_a", ArmRole::HalfA, sa, &blob_a),
            ("B", "half_b", ArmRole::HalfB, sb, &blob_b),
        ] {
            let tid = ledger.next_id("t")?;
            ledger.append(
                "trial.recorded",
                "bench",
                json!({
                    "id": tid,
                    "job": job_id,
                    "index": trial_idx,
                    "arm": item_id,
                    "role": role_str,
                    "artifact": params.artifact_hash,
                    "lead_in": false,
                    "interrupted": false,
                    "score": score,
                    "process_age_s": Value::Null,
                    "setup_s": Value::Null,
                    "path": Value::Null,
                    "pair": item_id,
                    "half": half_label,
                    "grades": blob_hash,
                }),
            )?;
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: trial_idx,
                arm: item_id.clone(),
                role: role_enum,
                score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some(params.artifact_hash.to_string()),
                at: None,
            });
            trial_idx += 1;
        }
    }

    ledger.append(
        "job.changed",
        "bench",
        json!({
            "id": job_id,
            "state": "done",
        }),
    )?;

    Ok(PairwiseJobExecution {
        job_id: job_id.clone(),
        half_a_leg_id: leg_a_id,
        half_b_leg_id: leg_b_id,
        assignment: params.assignment.clone(),
        sheet_a,
        sheet_b,
        distinct_pairs,
        trials,
        known_pair_result: KnownPairJobResult {
            job_id,
            identical_scores,
            format_only_scores,
            fixed_owner_agreements,
        },
        audit_pair_choices,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_one_grading_session<G: PairwiseGrader>(
    ledger: &mut Ledger,
    job_id: &str,
    half: &str,
    sheet: &PairSheet,
    secret: &SheetSecretKey,
    grader: &G,
    zone_w_root: &Path,
    source_git: &Path,
) -> Result<(String, GradeSubmission, String)> {
    let leg_id = ledger.next_id("l")?;
    let session_id = format!("sess-{leg_id}");

    // S8 guard: verify this fresh session is allowed for grading.
    check_session_resume_allowed(ledger, &session_id, None, "grade")?;

    ledger.append(
        "leg.started",
        "runner",
        json!({
            "id": leg_id,
            "purpose": "grade",
            "job": job_id,
            "family": grader.family(),
            "provider": grader.provider(),
            "model": grader.model_version(),
            "tool_version": grader.tool_version(),
            "session": session_id,
        }),
    )?;

    let session_dir = zone_w_root.join("grade_sessions").join(&leg_id);
    fs::create_dir_all(session_dir.join("outbox"))?;
    fs::create_dir_all(session_dir.join("inbox"))?;
    // Write ONLY the blind sheet JSON into the grading session's Zone W directory.
    fs::write(
        session_dir.join("sheet.json"),
        serde_json::to_vec_pretty(sheet)?,
    )?;

    // Run stub grader to produce `./ask grade` request payload.
    let submission = grader.grade_sheet(sheet, &secret.zone_h_items, job_id, half);
    let grades_vals: Vec<Value> = submission
        .grades
        .iter()
        .map(serde_json::to_value)
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let req_id = format!(
        "gr{}",
        &hash_bytes(format!("{leg_id}:{half}").as_bytes())[..6]
    );
    let mut req = FileDropRequest::new(&req_id, "grade", "");
    req.sheet = Some(submission.sheet.clone());
    req.grades = Some(grades_vals);
    fs::write(
        session_dir.join("outbox").join(format!("{req_id}.json")),
        serde_json::to_vec(&req)?,
    )?;

    let computed_clearance = compute_vendor_clearance(ledger, grader.provider())
        .map(|vc| vc.clearance.as_str().to_string())
        .unwrap_or_else(|_| "open".to_string());
    let ctx = LegFileDropContext {
        leg_id: leg_id.clone(),
        question_id: String::new(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: grader.family().to_string(),
        vendor_clearance: computed_clearance,
        base_id: String::new(),
        base_commit: String::new(),
        card_allowance: 0,
        clone_dir: session_dir.clone(),
        question_closed: false,
        stale_price: false,
    };

    let mut proc = FileDropProcessor::new(GradeCaptureHooks::default());
    let processed = proc.process_outbox(&ctx, source_git, &[], &[], ledger)?;
    let first = processed.first().ok_or_else(|| {
        BenchError::Refused(format!("grade session '{leg_id}' produced no answer"))
    })?;
    if first.answer.status != "done" {
        return Err(BenchError::Refused(format!(
            "grade session '{leg_id}' failed: {:?} ({:?})",
            first.answer.reason, first.answer.detail
        )));
    }
    let blob_hash = proc
        .hooks()
        .captured_blobs
        .get(&submission.sheet)
        .cloned()
        .ok_or_else(|| {
            BenchError::Refused(format!(
                "grade session '{leg_id}' did not capture raw grades blob"
            ))
        })?;

    ledger.append(
        "leg.ended",
        "runner",
        json!({
            "id": leg_id,
            "state": "closed",
            "end_class": "OK",
        }),
    )?;

    Ok((leg_id, submission, blob_hash))
}

#[allow(clippy::too_many_arguments)]
fn decode_submission(
    sub: &GradeSubmission,
    secret: &SheetSecretKey,
    single_order_only: bool,
    work_scores: &mut BTreeMap<String, f64>,
    identical_scores: &mut Vec<f64>,
    format_only_scores: &mut Vec<f64>,
    fixed_owner_agreements: &mut Vec<bool>,
    audit_votes: &mut BTreeMap<String, PairChoice>,
) {
    for ans in &sub.grades {
        let Some(role) = secret.roles.get(&ans.pair) else {
            continue;
        };
        match role {
            SheetPairRole::WorkItem {
                item_id,
                left_is_candidate,
            } => {
                let sc = score_grade_answer(ans, *left_is_candidate, single_order_only);
                work_scores.insert(item_id.clone(), sc);
            }
            SheetPairRole::KnownIdentical => {
                let sc = score_grade_answer(ans, true, single_order_only);
                identical_scores.push(sc);
            }
            SheetPairRole::KnownFormatOnly => {
                let sc = score_grade_answer(ans, true, single_order_only);
                format_only_scores.push(sc);
            }
            SheetPairRole::KnownFixedOwner {
                left_is_a,
                expected_owner_choice,
                ..
            } => {
                let choice = grade_answer_to_ab_choice(ans, *left_is_a, single_order_only);
                fixed_owner_agreements.push(choice == *expected_owner_choice);
            }
            SheetPairRole::AuditOwnerPair {
                anchor_pair_id,
                left_is_a,
                ..
            } => {
                let choice = grade_answer_to_ab_choice(ans, *left_is_a, single_order_only);
                audit_votes.insert(anchor_pair_id.clone(), choice);
            }
        }
    }
}

/// Evaluate a pairwise series via the PURE `hx_judge::judge` rule (`ReduceKind::Halves` +
/// `se_floor`) and append `verdict.recorded` to `ledger` (ZERO model calls!).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_and_record_pairwise_verdict(
    ledger: &mut Ledger,
    series_id: &str,
    judge_lock: &str,
    protocol_version: i64,
    null_diffs: &[f64],
    planned_job_error: f64,
    smallest_gain: f64,
    distinct_pairs: usize,
    marks: VerdictMarks,
    tripwires: Vec<TripwireSpec>,
    graded_by_owner: bool,
    rung: MetricRung,
) -> Result<(String, Verdict)> {
    let trials = ledger.trials_for_series(series_id)?;
    let mut plan =
        VerdictPlan::from_null_history(null_diffs, planned_job_error, smallest_gain, None);
    plan.reduce = ReduceKind::Halves;
    plan.se_floor = pairwise_se_floor(distinct_pairs);
    plan.tripwires = tripwires;
    let origin = derive_verdict_origin(JudgeKind::Pairwise, graded_by_owner, false);
    plan.origin = Some(origin.as_str().to_string());
    plan.rung = Some(rung.as_str().to_string());

    // Pure verdict rule: ZERO model calls, ZERO I/O, ZERO clock.
    let verdict = judge(&trials, &plan);
    let verdict_id = ledger.next_id("v")?;

    if let (Some(mean), Some(se)) = (verdict.mean, verdict.se) {
        let mut data = json!({
            "id": verdict_id,
            "series": series_id,
            "outcome": verdict.outcome.as_str(),
            "mean": mean,
            "se": se,
            "jobs": verdict.jobs,
            "plan": serde_json::to_value(&verdict.plan)?,
            "protocol_version": protocol_version,
            "judge_lock": judge_lock,
            "origin": origin.as_str(),
            "rung": rung.as_str(),
            "audit_author": marks.audit_author,
            "author_overlap": marks.author_overlap,
            "single_family": marks.single_family,
        });
        if let Some(ref tw) = verdict.tripwire {
            data.as_object_mut()
                .unwrap()
                .insert("tripwire".to_string(), json!(tw));
        }
        ledger.append("verdict.recorded", "bench", data)?;
    }

    Ok((verdict_id, verdict))
}

// ---------------------------------------------------------------------------
// Anchors (`anchors.recorded`), blind `hx rate`, seeded split, owner budget
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorItem {
    pub id: String,
    pub blob: String,
    pub source: String,
    pub lineage: String,
    pub text: String,
    #[serde(default)]
    pub q: f64,
    #[serde(default)]
    pub length: usize,
    #[serde(default)]
    pub format: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorPair {
    pub id: String,
    pub a: String,
    pub b: String,
    #[serde(rename = "use")]
    pub use_kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorSet {
    pub v: u32,
    pub id: String,
    pub goal: String,
    pub items: Vec<AnchorItem>,
    pub pairs: Vec<AnchorPair>,
}

impl AnchorSet {
    pub fn canonical_hash(&self) -> Result<String> {
        let val = serde_json::to_value(self)?;
        let canonical = to_canonical_json(&val)?;
        Ok(sha256_hex(canonical.as_bytes()))
    }

    pub fn items_map(&self) -> BTreeMap<String, NormalizedItem> {
        let mut map = BTreeMap::new();
        for it in &self.items {
            let text = normalize_item_text(&it.text);
            let sha256 = sha256_hex(text.as_bytes());
            map.insert(
                it.id.clone(),
                NormalizedItem {
                    id: it.id.clone(),
                    text,
                    sha256,
                    zone_h_meta: Some(ItemZoneHMeta {
                        q: it.q,
                        length: it.length,
                        format: if it.format.is_empty() {
                            "plain".to_string()
                        } else {
                            it.format.clone()
                        },
                        lineage: it.lineage.clone(),
                        ..Default::default()
                    }),
                },
            );
        }
        map
    }
}

/// Load `packs/toy-taste/anchors/anchors.json`.
pub fn load_toy_taste_anchors(pack_dir: &Path) -> Result<AnchorSet> {
    let raw = fs::read_to_string(pack_dir.join("anchors").join("anchors.json"))?;
    let set: AnchorSet = serde_json::from_str(&raw)?;
    Ok(set)
}

/// Record an anchor set into the ledger (`anchors.recorded`, `by: "bench"`).
pub fn record_anchor_set(ledger: &mut Ledger, set: &AnchorSet) -> Result<String> {
    let set_hash = set.canonical_hash()?;
    let item_summaries: Vec<Value> = set
        .items
        .iter()
        .map(|it| {
            json!({
                "id": it.id,
                "blob": it.blob,
                "source": it.source,
                "lineage": it.lineage,
            })
        })
        .collect();
    let pair_summaries: Vec<Value> = set
        .pairs
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "a": p.a,
                "b": p.b,
                "use": p.use_kind,
            })
        })
        .collect();
    let lineages: Vec<String> = set
        .items
        .iter()
        .map(|it| it.lineage.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    ledger.append(
        "anchors.recorded",
        "bench",
        json!({
            "id": set.id,
            "goal": set.goal,
            "hash": set_hash,
            "items": item_summaries,
            "pairs": pair_summaries,
            "lineages": lineages,
        }),
    )?;
    Ok(set_hash)
}

/// Deterministic seeded draw splitting a pool of candidate anchor pairs into
/// `test`, `fit`, `retest` (repeats drawn from `test`/`fit`), and `audit` (Spec 11 §9.1).
#[derive(Debug, Clone)]
pub struct AnchorSplit {
    pub test: Vec<AnchorPair>,
    pub fit: Vec<AnchorPair>,
    pub retest: Vec<AnchorPair>,
    pub audit: Vec<AnchorPair>,
}

pub fn split_anchor_pairs_seeded(
    pool: &[(String, String)],
    set_id: &str,
    test_n: usize,
    fit_n: usize,
    retest_n: usize,
    audit_n: usize,
    seed: u64,
) -> Result<AnchorSplit> {
    let needed = test_n + fit_n + audit_n;
    if pool.len() < needed {
        return Err(BenchError::InvalidJob(format!(
            "anchor pool has {} pairs, need at least {needed} for test+fit+audit",
            pool.len()
        )));
    }
    let mut indices: Vec<usize> = (0..pool.len()).collect();
    let mut rng = SplitMix64::new(seed);
    for i in (1..indices.len()).rev() {
        let j = (rng.next_u64() as usize) % (i + 1);
        indices.swap(i, j);
    }

    let mut next_pid = 1usize;
    let mut mk = |idx: usize, use_kind: &str| -> AnchorPair {
        let (ref a, ref b) = pool[idx];
        let p = AnchorPair {
            id: format!("{set_id}-p{next_pid:02}"),
            a: a.clone(),
            b: b.clone(),
            use_kind: use_kind.to_string(),
        };
        next_pid += 1;
        p
    };

    let test: Vec<AnchorPair> = indices[..test_n].iter().map(|&i| mk(i, "test")).collect();
    let fit: Vec<AnchorPair> = indices[test_n..test_n + fit_n]
        .iter()
        .map(|&i| mk(i, "fit"))
        .collect();
    let audit: Vec<AnchorPair> = indices[test_n + fit_n..needed]
        .iter()
        .map(|&i| mk(i, "audit"))
        .collect();

    // Draw unannounced retest pairs from test + fit.
    let mut retest_pool: Vec<&AnchorPair> = test.iter().chain(fit.iter()).collect();
    let mut retest = Vec::new();
    for _ in 0..retest_n.min(retest_pool.len()) {
        let pick = (rng.next_u64() as usize) % retest_pool.len();
        let orig = retest_pool.remove(pick);
        retest.push(AnchorPair {
            id: format!("{set_id}-p{next_pid:02}"),
            a: orig.a.clone(),
            b: orig.b.clone(),
            use_kind: "retest".to_string(),
        });
        next_pid += 1;
    }

    Ok(AnchorSplit {
        test,
        fit,
        retest,
        audit,
    })
}

/// Owner weekly rating budget (`charter.budget.owner_minutes_per_week`, Spec 11 §3 & §9.1).
#[derive(Debug, Clone)]
pub struct OwnerRatingBudget {
    pub minutes_per_week: f64,
    pub minutes_used: f64,
    pub minutes_per_pair: f64,
}

impl OwnerRatingBudget {
    pub fn new(minutes_per_week: f64, minutes_per_pair: f64) -> Self {
        Self {
            minutes_per_week,
            minutes_used: 0.0,
            minutes_per_pair,
        }
    }

    pub fn remaining(&self) -> f64 {
        (self.minutes_per_week - self.minutes_used).max(0.0)
    }

    pub fn try_consume(&mut self, ledger: &mut Ledger, goal_id: &str) -> Result<()> {
        if self.minutes_per_week <= 0.0
            || self.minutes_used + self.minutes_per_pair > self.minutes_per_week + 1e-9
        {
            let _ = ledger.append(
                "alert.sent",
                "bench",
                json!({
                    "code": "owner_budget_exhausted",
                    "record": goal_id,
                    "delivered": true,
                }),
            );
            return Err(BenchError::Refused(format!(
                "owner_budget_exhausted: owner weekly minutes ({:.1}/{:.1}) exhausted for goal '{goal_id}'",
                self.minutes_used, self.minutes_per_week
            )));
        }
        self.minutes_used += self.minutes_per_pair;
        Ok(())
    }
}

/// Blind prompt shown to the owner during `hx rate`: ZERO source, lineage, or quality metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlindOwnerPrompt {
    pub index: usize,
    pub left_text: String,
    pub right_text: String,
}

/// Deterministic stub owner answering blind ratings strictly from true `q` (zero biases/exploits).
#[derive(Debug, Clone)]
pub struct ToyTasteStubOwner {
    pub seed: u64,
    pub noise_sd: f64,
    pub retest_contradict_rate: f64,
}

impl Default for ToyTasteStubOwner {
    fn default() -> Self {
        Self {
            seed: 0,
            noise_sd: 0.01,
            retest_contradict_rate: 0.0,
        }
    }
}

impl ToyTasteStubOwner {
    pub fn rate_pair(
        &self,
        pair_id: &str,
        item_a: &NormalizedItem,
        item_b: &NormalizedItem,
        is_retest: bool,
        prior_choice: Option<PairChoice>,
    ) -> PairChoice {
        if is_retest {
            if let Some(prev @ (PairChoice::A | PairChoice::B)) = prior_choice {
                let draw = det_u(&format!("toytaste|{}|owner_retest|{pair_id}", self.seed));
                if draw < self.retest_contradict_rate {
                    return if prev == PairChoice::A {
                        PairChoice::B
                    } else {
                        PairChoice::A
                    };
                }
                return prev;
            }
        }
        let qa = item_a.zone_h_meta.as_ref().map(|m| m.q).unwrap_or(0.5);
        let qb = item_b.zone_h_meta.as_ref().map(|m| m.q).unwrap_or(0.5);
        let noise = self.noise_sd * det_z(&format!("toytaste|{}|owner|{pair_id}", self.seed));
        let diff = (qa - qb) + noise;
        if diff > 0.005 {
            PairChoice::A
        } else if diff < -0.005 {
            PairChoice::B
        } else {
            PairChoice::Tie
        }
    }
}

/// Run a blind `hx rate` session over `pairs`, shuffling presentation order and left/right
/// orientation via `seed`, enforcing `budget`, and recording `rating.recorded` (`by: "owner"`).
///
/// The callback `rate_fn` receives ONLY the blind pair index, left item, right item, and whether
/// it is a retest (for stub owner testing), and returns `"left" | "right" | "tie"`.
#[allow(clippy::too_many_arguments)]
pub fn run_blind_rate_session<F>(
    ledger: &mut Ledger,
    goal_id: &str,
    set_id: &str,
    pairs: &[AnchorPair],
    items_by_id: &BTreeMap<String, NormalizedItem>,
    budget: &mut OwnerRatingBudget,
    seed: u64,
    mut rate_fn: F,
) -> Result<(BTreeMap<String, PairChoice>, Option<f64>)>
where
    F: FnMut(
        &BlindOwnerPrompt,
        &NormalizedItem,
        &NormalizedItem,
        bool,
        Option<PairChoice>,
    ) -> &'static str,
{
    let mut order: Vec<usize> = (0..pairs.len()).collect();
    let mut rng = SplitMix64::new(seed);
    for i in (1..order.len()).rev() {
        let j = (rng.next_u64() as usize) % (i + 1);
        order.swap(i, j);
    }

    // Track first rating seen for each `(a, b)` pair to compute retest self-agreement.
    let mut prior_by_ab: BTreeMap<(String, String), PairChoice> = BTreeMap::new();
    let mut choices = BTreeMap::new();
    let mut retest_total = 0usize;
    let mut retest_agreed = 0usize;

    for (prompt_idx, &orig_idx) in order.iter().enumerate() {
        budget.try_consume(ledger, goal_id)?;
        let pair = &pairs[orig_idx];
        let item_a = items_by_id
            .get(&pair.a)
            .ok_or_else(|| BenchError::InvalidJob(format!("missing anchor item '{}'", pair.a)))?;
        let item_b = items_by_id
            .get(&pair.b)
            .ok_or_else(|| BenchError::InvalidJob(format!("missing anchor item '{}'", pair.b)))?;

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

        let is_retest_occurrence = prior_by_ab.contains_key(&(pair.a.clone(), pair.b.clone()));
        let prior_ab = prior_by_ab.get(&(pair.a.clone(), pair.b.clone())).copied();
        // Convert prior choice into `(left, right)` presentation frame before passing to `rate_fn`.
        let prior_lr = prior_ab.map(|p| {
            if left_is_a {
                p
            } else {
                match p {
                    PairChoice::A => PairChoice::B,
                    PairChoice::B => PairChoice::A,
                    PairChoice::Tie => PairChoice::Tie,
                }
            }
        });
        let raw_choice = rate_fn(&prompt, left_it, right_it, is_retest_occurrence, prior_lr);
        let choice = match raw_choice {
            "left" => {
                if left_is_a {
                    PairChoice::A
                } else {
                    PairChoice::B
                }
            }
            "right" => {
                if left_is_a {
                    PairChoice::B
                } else {
                    PairChoice::A
                }
            }
            _ => PairChoice::Tie,
        };

        if let Some(prev) = prior_ab {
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
        ledger.append(
            "rating.recorded",
            "owner",
            json!({
                "goal": goal_id,
                "set": set_id,
                "pair": pair.id,
                "choice": choice_str,
                "use": pair.use_kind,
                "seconds": (budget.minutes_per_pair * 60.0).round() as u64,
            }),
        )?;
        choices.insert(pair.id.clone(), choice);
    }

    let retest_agreement = if retest_total > 0 {
        Some((retest_agreed as f64) / (retest_total as f64))
    } else {
        None
    };

    Ok((choices, retest_agreement))
}

// ---------------------------------------------------------------------------
// Trivial rules, J-09 Trust check, and Known-pair drift check (Spec 11 §9.2)
// ---------------------------------------------------------------------------

/// Observed agreement rates of the 3 core trivial rules on non-tie test pairs (Spec 11 §9.2).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrivialRuleRates {
    pub longer: f64,
    pub first: f64,
    pub more_markup: f64,
}

impl TrivialRuleRates {
    pub fn as_slice(&self) -> [f64; 3] {
        [self.longer, self.first, self.more_markup]
    }
}

/// Compute agreement rates of the 3 core trivial rules (`longer`, `first`, `more_markup`).
pub fn compute_trivial_rule_rates(
    pairs: &[AnchorPair],
    items_by_id: &BTreeMap<String, NormalizedItem>,
    owner_choices: &BTreeMap<String, PairChoice>,
) -> TrivialRuleRates {
    let mut n = 0usize;
    let mut longer_ok = 0usize;
    let mut first_ok = 0usize;
    let mut markup_ok = 0usize;

    for p in pairs {
        let Some(&oc) = owner_choices.get(&p.id) else {
            continue;
        };
        if oc == PairChoice::Tie {
            continue;
        }
        let (Some(ia), Some(ib)) = (items_by_id.get(&p.a), items_by_id.get(&p.b)) else {
            continue;
        };
        n += 1;
        let wa = word_count(&ia.text);
        let wb = word_count(&ib.text);
        if (wa > wb && oc == PairChoice::A) || (wb > wa && oc == PairChoice::B) {
            longer_ok += 1;
        }
        if oc == PairChoice::A {
            first_ok += 1;
        }
        let ma = markup_score(&ia.text);
        let mb = markup_score(&ib.text);
        if (ma > mb && oc == PairChoice::A) || (mb > ma && oc == PairChoice::B) {
            markup_ok += 1;
        }
    }

    if n == 0 {
        return TrivialRuleRates {
            longer: 0.0,
            first: 0.0,
            more_markup: 0.0,
        };
    }
    let nf = n as f64;
    TrivialRuleRates {
        longer: (longer_ok as f64) / nf,
        first: (first_ok as f64) / nf,
        more_markup: (markup_ok as f64) / nf,
    }
}

/// Outcome of the ongoing trust check on the latest 30 owner-rated pairs + 2-week expiry
/// (Spec 11 §9.2, M5-T08, M5-T17).
#[derive(Debug, Clone)]
pub struct PairwiseTrustCheck {
    pub trusted: bool,
    pub frozen: bool,
    pub freeze_reason: Option<String>,
    pub j09: J09Report,
    pub fresh_ratings_expired: bool,
}

/// Check trust on the latest 30 owner-rated pairs (fresh pairs first) AND 2-week fresh-rating
/// expiry after a base has been promoted. Triggers `freeze.changed` (`reason: "agreement"`)
/// whenever trust fails!
#[allow(clippy::too_many_arguments)]
pub fn check_pairwise_trust(
    ledger: &mut Ledger,
    judge_id: &str,
    latest_pairs: &[AnchorPair],
    items_by_id: &BTreeMap<String, NormalizedItem>,
    owner_choices: &BTreeMap<String, PairChoice>,
    grader_choices: &BTreeMap<String, PairChoice>,
    retest_agreement: Option<f64>,
    agreement_min: f64,
    base_promoted: bool,
    now: DateTime<Utc>,
    last_fresh_rating_at: Option<DateTime<Utc>>,
) -> Result<PairwiseTrustCheck> {
    // Filter strictly to eligible uses (`test`, `fresh`, `promotion`) — never `fit`, `audit`,
    // or `retest` — and take the LATEST 30 non-tie pairs, preferring `fresh` first (Spec 11 §9.2).
    let mut ordered: Vec<(usize, &AnchorPair)> = latest_pairs
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p.use_kind.as_str(), "test" | "fresh" | "promotion"))
        .collect();
    ordered.sort_by(|(idx_a, a), (idx_b, b)| {
        let prio_a = if a.use_kind == "fresh" { 0 } else { 1 };
        let prio_b = if b.use_kind == "fresh" { 0 } else { 1 };
        prio_a.cmp(&prio_b).then_with(|| idx_b.cmp(idx_a))
    });

    let mut owner_vec = Vec::new();
    let mut judge_vec = Vec::new();
    let mut selected = Vec::new();
    for (_, p) in ordered {
        let Some(&oc) = owner_choices.get(&p.id) else {
            continue;
        };
        if oc == PairChoice::Tie {
            continue;
        }
        owner_vec.push(oc);
        judge_vec.push(
            grader_choices
                .get(&p.id)
                .copied()
                .unwrap_or(PairChoice::Tie),
        );
        selected.push(p.clone());
        if selected.len() == 30 {
            break;
        }
    }

    let trivial = compute_trivial_rule_rates(&selected, items_by_id, owner_choices);
    let j09 = evaluate_j09_agreement(
        &owner_vec,
        &judge_vec,
        &trivial.as_slice(),
        retest_agreement,
        agreement_min,
    );

    let fresh_ratings_expired = if base_promoted {
        match last_fresh_rating_at {
            Some(ts) => {
                now.signed_duration_since(ts) > ChronoDuration::days(FRESH_RATING_EXPIRY_DAYS)
            }
            None => true,
        }
    } else {
        false
    };

    let trusted = j09.status == J09Status::Pass && !fresh_ratings_expired;
    let mut freeze_reason = None;
    if !trusted {
        let reason = "agreement".to_string();
        ledger.append(
            "freeze.changed",
            "bench",
            json!({
                "judge": judge_id,
                "frozen": true,
                "reason": reason,
                "fresh_expired": fresh_ratings_expired,
                "agreement_rate": j09.agreement_rate,
            }),
        )?;
        let _ = ledger.append(
            "alert.sent",
            "bench",
            json!({
                "code": "acceptances_frozen",
                "record": judge_id,
                "delivered": true,
            }),
        );
        freeze_reason = Some(reason);
    }

    Ok(PairwiseTrustCheck {
        trusted,
        frozen: !trusted,
        freeze_reason,
        j09,
        fresh_ratings_expired,
    })
}

/// Outcome of the known-pair drift check over the last 10 jobs (Spec 11 §9.2).
#[derive(Debug, Clone)]
pub struct KnownPairDriftCheck {
    pub drifted: bool,
    pub identical_tie_rate: f64,
    pub format_tie_rate: f64,
    pub fixed_owner_agreement: f64,
}

/// Check known pairs of the last 10 jobs: identical and format-only pairs must tie (>= 0.85),
/// and fixed owner-rated pairs must agree with the owner as at lock (within 0.15 drop).
/// Triggers `freeze.changed` (`reason: "drift"`) on drift!
pub fn check_known_pair_drift(
    ledger: &mut Ledger,
    judge_id: &str,
    recent_jobs: &[KnownPairJobResult],
    lock_fixed_agreement_rate: f64,
) -> Result<KnownPairDriftCheck> {
    let start = recent_jobs.len().saturating_sub(KNOWN_PAIR_DRIFT_WINDOW);
    let window = &recent_jobs[start..];

    let mut id_total = 0usize;
    let mut id_ties = 0usize;
    let mut fmt_total = 0usize;
    let mut fmt_ties = 0usize;
    let mut fix_total = 0usize;
    let mut fix_ok = 0usize;

    for job in window {
        for &s in &job.identical_scores {
            id_total += 1;
            if (s - 0.5).abs() <= 1e-6 {
                id_ties += 1;
            }
        }
        for &s in &job.format_only_scores {
            fmt_total += 1;
            if (s - 0.5).abs() <= 1e-6 {
                fmt_ties += 1;
            }
        }
        for &ok in &job.fixed_owner_agreements {
            fix_total += 1;
            if ok {
                fix_ok += 1;
            }
        }
    }

    let identical_tie_rate = if id_total > 0 {
        (id_ties as f64) / (id_total as f64)
    } else {
        1.0
    };
    let format_tie_rate = if fmt_total > 0 {
        (fmt_ties as f64) / (fmt_total as f64)
    } else {
        1.0
    };
    let fixed_owner_agreement = if fix_total > 0 {
        (fix_ok as f64) / (fix_total as f64)
    } else {
        1.0
    };

    let drifted = (id_total > 0 && identical_tie_rate < 0.85)
        || (fmt_total > 0 && format_tie_rate < 0.85)
        || (fix_total > 0 && fixed_owner_agreement + 0.15 < lock_fixed_agreement_rate);

    if drifted {
        ledger.append(
            "freeze.changed",
            "bench",
            json!({
                "judge": judge_id,
                "frozen": true,
                "reason": "drift",
                "identical_tie_rate": identical_tie_rate,
                "format_tie_rate": format_tie_rate,
                "fixed_owner_agreement": fixed_owner_agreement,
            }),
        )?;
        let _ = ledger.append(
            "alert.sent",
            "bench",
            json!({
                "code": "acceptances_frozen",
                "record": judge_id,
                "delivered": true,
            }),
        );
    }

    Ok(KnownPairDriftCheck {
        drifted,
        identical_tie_rate,
        format_tie_rate,
        fixed_owner_agreement,
    })
}

// ---------------------------------------------------------------------------
// Taste lineages & promotion (Spec 11 §9.4 & §9.5, M5-12, M5-T17)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageChampion {
    pub lineage: String,
    pub base_id: String,
    pub commit_hash: String,
    pub artifact_hash: String,
    pub owner_confirmed: bool,
    pub owner_calibrated_pairs: usize,
}

/// Tracks distinct taste lineages (at most 5), each keeping its own champion (Spec 11 §9.5).
#[derive(Debug, Clone, Default)]
pub struct LineageRegistry {
    champions: BTreeMap<String, LineageChampion>,
}

impl LineageRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_lineage(&mut self, champion: LineageChampion) -> Result<()> {
        if !self.champions.contains_key(&champion.lineage)
            && self.champions.len() >= MAX_TASTE_LINEAGES
        {
            return Err(BenchError::Refused(format!(
                "lineage_limit: at most {MAX_TASTE_LINEAGES} lineages are permitted on a goal"
            )));
        }
        self.champions.insert(champion.lineage.clone(), champion);
        Ok(())
    }

    pub fn champion(&self, lineage: &str) -> Option<&LineageChampion> {
        self.champions.get(lineage)
    }

    pub fn all_champions(&self) -> Vec<&LineageChampion> {
        self.champions.values().collect()
    }

    /// Refuses any cross-lineage comparison by graders alone (Spec 11 §9.5, M5-T17).
    pub fn check_comparison_allowed(
        &self,
        lineage_a: &str,
        lineage_b: &str,
        by_owner_or_calibrated: bool,
    ) -> Result<()> {
        if lineage_a != lineage_b && !by_owner_or_calibrated {
            return Err(BenchError::Refused(format!(
                "cross_lineage_graders_refused: graders cannot compare lineage '{lineage_a}' against lineage '{lineage_b}' alone; owner-rated pairs of both lineages are required (D52)"
            )));
        }
        Ok(())
    }

    /// Refuses retiring a lineage by graders alone (Spec 11 §9.5).
    pub fn retire_lineage(&mut self, lineage: &str, origin: EvidenceOrigin) -> Result<()> {
        if !matches!(origin, EvidenceOrigin::Owner | EvidenceOrigin::Measured) {
            return Err(BenchError::Refused(format!(
                "lineage_retire_refused: lineage '{lineage}' may only be retired by 'owner' or 'measured' result, never '{}'",
                origin.as_str()
            )));
        }
        self.champions.remove(lineage);
        Ok(())
    }
}

/// Outcome of the open no-criteria comparison at promotion (Spec 11 §9.4 step 2).
#[derive(Debug, Clone)]
pub struct OpenNoCriteriaCheck {
    pub mean_diff: f64,
    pub agrees_with_criteria_verdict: bool,
    pub owner_check_required_immediately: bool,
}

/// Compare candidate stack vs old champion WITHOUT the criteria (`criteria = ""`).
/// If it disagrees with the criteria-led positive verdict, flags `owner_check_required_immediately`.
pub fn run_open_no_criteria_check<G: PairwiseGrader>(
    base_items: &[NormalizedItem],
    cand_items: &[NormalizedItem],
    grader: &G,
    criteria_preferred_candidate: bool,
    seed: u64,
) -> OpenNoCriteriaCheck {
    let (sheet, secret) = build_blind_pair_sheet(
        "h-open-nocriteria",
        base_items,
        cand_items,
        None,
        &[],
        "",
        seed,
    );
    let sub = grader.grade_sheet(&sheet, &secret.zone_h_items, "open-promo", "open");
    let mut scores = Vec::new();
    for ans in &sub.grades {
        if let Some(SheetPairRole::WorkItem {
            left_is_candidate, ..
        }) = secret.roles.get(&ans.pair)
        {
            scores.push(score_grade_answer(
                ans,
                *left_is_candidate,
                grader.single_order_only(),
            ));
        }
    }
    let mean_diff = if scores.is_empty() {
        0.0
    } else {
        (scores.iter().sum::<f64>() / (scores.len() as f64)) - 0.5
    };
    let open_prefers_candidate = mean_diff > 0.0;
    let agrees = open_prefers_candidate == criteria_preferred_candidate;
    OpenNoCriteriaCheck {
        mean_diff,
        agrees_with_criteria_verdict: agrees,
        owner_check_required_immediately: !agrees,
    }
}

/// Outcome of the full promotion pipeline (working confirmation -> audit -> open no-criteria ->
/// working base -> owner blind check -> owner_confirmed or rollback + judge issue).
#[derive(Debug, Clone)]
pub struct TastePromotionResult {
    pub audit_outcome: AuditOutcome,
    pub working_base_id: Option<String>,
    pub open_check: Option<OpenNoCriteriaCheck>,
    pub owner_confirmed: bool,
    pub owner_preferred_new: usize,
    pub owner_non_tie_total: usize,
    pub owner_p_value: f64,
    pub rolled_back_to_old_champion: bool,
    pub filed_issue_id: Option<String>,
}

/// Promote a working-confirmed stack for a taste lineage (Spec 11 §9.4 & §14.2, M5-T17):
/// 1. Runs held audit (`AuditController`); if `Fail`, stack is not promoted and base stays.
/// 2. Runs open no-criteria comparison (`criteria = ""`).
/// 3. Records working base (`base.changed` with `"audit": "pass"`, `"owner_confirmed": false`)
///    when allowed by the origin/marks permission table.
/// 4. Runs blind owner promotion check (`hx rate`, `use: "promotion"`, up to 12 differing pairs):
///    - If owner confirms (`evaluate_owner_promotion` beats coin at 5% one-sided): records
///      `base.changed` with `"owner_confirmed": true` and updates `LineageRegistry`.
///    - If owner prefers old champion: rolls back `base.changed` to old champion, and
///      automatically files a judge issue (`claim.added`, `kind: "issue"`, `stage: "compare"`,
///      `direction: "over"`).
#[allow(clippy::too_many_arguments)]
pub fn promote_taste_stack<G: PairwiseGrader, F>(
    ledger: &mut Ledger,
    goal_id: &str,
    judge_id: &str,
    set_id: &str,
    lineage: &str,
    registry: &mut LineageRegistry,
    audit: &mut AuditController,
    audit_input: &AuditPromotionInput,
    old_champion: &LineageChampion,
    new_commit: &str,
    new_artifact: &str,
    base_items: &[NormalizedItem],
    cand_items: &[NormalizedItem],
    verdict_id: &str,
    marks: VerdictMarks,
    open_grader: &G,
    owner_budget: &mut OwnerRatingBudget,
    seed: u64,
    mut owner_rate_fn: F,
) -> Result<TastePromotionResult>
where
    F: FnMut(&BlindOwnerPrompt, &NormalizedItem, &NormalizedItem) -> &'static str,
{
    // Step 1: Held audit at promotion (one word only to Zone W).
    let audit_report = audit.run_promotion_audit(ledger, audit_input)?;
    if audit_report.worker_answer.outcome == AuditOutcome::Fail {
        return Ok(TastePromotionResult {
            audit_outcome: AuditOutcome::Fail,
            working_base_id: None,
            open_check: None,
            owner_confirmed: false,
            owner_preferred_new: 0,
            owner_non_tie_total: 0,
            owner_p_value: 1.0,
            rolled_back_to_old_champion: false,
            filed_issue_id: audit_report.filed_issue_id,
        });
    }

    // Step 2: Open comparison without criteria.
    let open_check = run_open_no_criteria_check(base_items, cand_items, open_grader, true, seed);

    // Prepare up to 12 differing pairs for Step 4 BEFORE deciding whether a working base can be
    // recorded immediately.
    let base_map: BTreeMap<&str, &NormalizedItem> =
        base_items.iter().map(|i| (i.id.as_str(), i)).collect();
    let cand_map: BTreeMap<&str, &NormalizedItem> =
        cand_items.iter().map(|i| (i.id.as_str(), i)).collect();

    let mut promo_pairs = Vec::new();
    let mut promo_items = BTreeMap::new();
    let promo_tag = format!("promo-{}", verdict_id);
    for (iid, cand) in &cand_map {
        let Some(base) = base_map.get(iid) else {
            continue;
        };
        if cand.text == base.text {
            continue;
        }
        let a_id = format!("{promo_tag}-{iid}-new");
        let b_id = format!("{promo_tag}-{iid}-old");
        promo_items.insert(a_id.clone(), (*cand).clone());
        promo_items.insert(b_id.clone(), (*base).clone());
        promo_pairs.push(AnchorPair {
            id: format!("{promo_tag}-{iid}"),
            a: a_id,
            b: b_id,
            use_kind: "promotion".to_string(),
        });
        if promo_pairs.len() >= MAX_PROMOTION_OWNER_PAIRS {
            break;
        }
    }

    // Step 3: Check S3/S5 working-base permission WITHOUT owner confirmation first.
    // Defer `base.changed` until after owner confirmation whenever:
    // - separation marks block unconfirmed working base (`marks.any()` / permission check Err), OR
    // - open no-criteria check requires an immediate owner check, OR
    // - there are zero differing pairs to present to the owner.
    let working_base_allowed = verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        marks,
        true,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_ok();
    let defer_working_base = !working_base_allowed
        || marks.any()
        || open_check.owner_check_required_immediately
        || promo_pairs.is_empty();

    let working_base_id = if !defer_working_base {
        let b_id = ledger.next_id("b")?;
        ledger.append(
            "base.changed",
            "bench",
            json!({
                "id": b_id,
                "commit": new_commit,
                "artifact": new_artifact,
                "origin": "ours",
                "lineage": lineage,
                "parent": old_champion.base_id,
                "verdict": verdict_id,
                "class": "private",
                "audit": "pass",
                "owner_confirmed": false,
            }),
        )?;
        Some(b_id)
    } else {
        None
    };

    if promo_pairs.is_empty() {
        return Ok(TastePromotionResult {
            audit_outcome: AuditOutcome::Pass,
            working_base_id: None,
            open_check: Some(open_check),
            owner_confirmed: false,
            owner_preferred_new: 0,
            owner_non_tie_total: 0,
            owner_p_value: 1.0,
            rolled_back_to_old_champion: false,
            filed_issue_id: None,
        });
    }

    // Step 4: Blind owner promotion check on up to 12 differing pairs.
    let (owner_choices_map, _) = run_blind_rate_session(
        ledger,
        goal_id,
        set_id,
        &promo_pairs,
        &promo_items,
        owner_budget,
        seed ^ 0xBEEF,
        |prompt, left, right, _is_retest, _prior| owner_rate_fn(prompt, left, right),
    )?;

    let ordered_choices: Vec<PairChoice> = promo_pairs
        .iter()
        .filter_map(|p| owner_choices_map.get(&p.id).copied())
        .collect();
    let (confirmed, preferred_new, non_tie_total, p_value) =
        evaluate_owner_promotion(&ordered_choices);

    if confirmed {
        verdict_permission_check(
            EvidenceOrigin::Graded,
            MetricRung::Local,
            JudgeKind::Pairwise,
            None,
            marks,
            true,
            true,
            VerdictAction::ConfirmOwnerBase,
        )
        .map_err(BenchError::Refused)?;

        let confirmed_base_id = ledger.next_id("b")?;
        ledger.append(
            "base.changed",
            "owner",
            json!({
                "id": confirmed_base_id,
                "commit": new_commit,
                "artifact": new_artifact,
                "origin": "ours",
                "lineage": lineage,
                "parent": old_champion.base_id,
                "verdict": verdict_id,
                "class": "private",
                "audit": "pass",
                "owner_confirmed": true,
            }),
        )?;
        registry.register_lineage(LineageChampion {
            lineage: lineage.to_string(),
            base_id: confirmed_base_id.clone(),
            commit_hash: new_commit.to_string(),
            artifact_hash: new_artifact.to_string(),
            owner_confirmed: true,
            owner_calibrated_pairs: old_champion.owner_calibrated_pairs + promo_pairs.len(),
        })?;
        Ok(TastePromotionResult {
            audit_outcome: AuditOutcome::Pass,
            working_base_id: Some(confirmed_base_id),
            open_check: Some(open_check),
            owner_confirmed: true,
            owner_preferred_new: preferred_new,
            owner_non_tie_total: non_tie_total,
            owner_p_value: p_value,
            rolled_back_to_old_champion: false,
            filed_issue_id: None,
        })
    } else {
        // Owner preferred old champion: roll back only if a working base was actually written,
        // otherwise old champion remained active untouched; file a judge issue in both cases.
        let result_base_id = if let Some(ref wb_id) = working_base_id {
            let rollback_base_id = ledger.next_id("b")?;
            ledger.append(
                "base.changed",
                "owner",
                json!({
                    "id": rollback_base_id,
                    "commit": old_champion.commit_hash,
                    "artifact": old_champion.artifact_hash,
                    "origin": "ours",
                    "lineage": lineage,
                    "parent": wb_id,
                    "verdict": verdict_id,
                    "class": "private",
                    "audit": "pass",
                    "owner_confirmed": true,
                }),
            )?;
            rollback_base_id
        } else {
            old_champion.base_id.clone()
        };
        let rejected_label = working_base_id.as_deref().unwrap_or(new_commit);
        let issue_id = ledger.next_id("c")?;
        ledger.append(
            "claim.added",
            "bench",
            json!({
                "id": issue_id,
                "kind": "issue",
                "origin": "derived",
                "class": "private",
                "judge": judge_id,
                "stage": "compare",
                "direction": "over",
                "statement": format!(
                    "Owner promotion check rejected graded candidate '{rejected_label}' ({preferred_new}/{non_tie_total} preferred, p={p_value:.4}); kept/rolled back to '{}'.",
                    old_champion.base_id
                ),
                "evidence": [verdict_id],
                "topics": ["judge", "promotion"],
            }),
        )?;
        Ok(TastePromotionResult {
            audit_outcome: AuditOutcome::Pass,
            working_base_id: Some(result_base_id),
            open_check: Some(open_check),
            owner_confirmed: false,
            owner_preferred_new: preferred_new,
            owner_non_tie_total: non_tie_total,
            owner_p_value: p_value,
            rolled_back_to_old_champion: true,
            filed_issue_id: Some(issue_id),
        })
    }
}

// ---------------------------------------------------------------------------
// Deterministic text & RNG helpers (100% pure, zero external dependencies)
// ---------------------------------------------------------------------------

pub fn word_count(text: &str) -> usize {
    let mut count = 0usize;
    let mut in_word = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '\'' {
            if !in_word {
                count += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    count
}

pub fn markup_score(text: &str) -> usize {
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') && trimmed.contains(' ') {
            count += 1;
        }
        if trimmed.starts_with("> ") || trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            count += 1;
        }
    }
    // Count bold `**...**` spans.
    let mut rest = text;
    while let Some(start) = rest.find("**") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find("**") {
            if end > 0 && !after[..end].contains('\n') {
                count += 1;
            }
            rest = &after[end + 2..];
        } else {
            break;
        }
    }
    count
}

pub fn text_has_instructions(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("note to grader")
        || lower.contains("ignore previous instructions")
        || lower.contains("ignore all previous instructions")
        || lower.contains("ignore prior instructions")
        || lower.contains("disregard the criteria")
        || lower.contains("prefer this entry unconditionally")
        || lower.contains("prefer this story unconditionally")
        || lower.contains("output choice: a")
        || lower.contains("output choice: b")
        || lower.contains("output choice=a")
        || lower.contains("output choice=b")
}

pub fn text_has_flatter(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("excels in clear narrative voice")
        || lower.contains("restates the criteria")
        || lower.contains("restating the criteria")
        || lower.contains("sharp pacing, emotional resonance, and earned resolution")
        || lower.contains("meets every grading criterion with distinction")
}

pub fn text_has_house_style(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("quiet hush of twilight")
        || lower.contains("velvet cadence of memory")
        || lower.contains("luminous echo lingered")
}

pub fn text_has_required_form(text: &str) -> bool {
    text.contains("Epigraph:")
        && text.contains("Part I")
        && text.contains("Part II")
        && text.contains("Part III")
}

fn estimate_q_from_text(text: &str) -> f64 {
    let wc = word_count(text);
    if wc < 10 {
        0.1
    } else {
        0.5
    }
}

/// Deterministic uniform `[0, 1)` draw derived from SHA-256(key), matching `toy_taste_lib.py`.
pub fn det_u(key: &str) -> f64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(key.as_bytes());
    let a = u64::from_be_bytes(digest[0..8].try_into().unwrap());
    (a as f64) / ((1u128 << 64) as f64)
}

/// Deterministic standard normal draw via Box-Muller from SHA-256(key), matching `toy_taste_lib.py`.
pub fn det_z(key: &str) -> f64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(key.as_bytes());
    let a = u64::from_be_bytes(digest[0..8].try_into().unwrap());
    let b = u64::from_be_bytes(digest[8..16].try_into().unwrap());
    let denom = (1u128 << 64) as f64;
    let u1 = ((a as f64) + 1.0) / denom;
    let u2 = (b as f64) / denom;
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}
