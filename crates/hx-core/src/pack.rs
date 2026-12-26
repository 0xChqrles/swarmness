//! Pack loader, strict validator, D57 `judge_lock`, editable path matcher,
//! and pack conformance runner (`docs/spec/03-pack-interface.md`, M0-05, M0-12).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use crate::canonical::compute_artifact_hash;
use crate::canonical::{is_executable_metadata, sha256_hex, to_canonical_json};
use crate::error::{HxCoreError, Result};

/// Reserved root entries in a leg's clone (`docs/spec/01-architecture.md` §7.2).
pub const RESERVED_ROOT_NAMES: &[&str] = &["ask", "brief.md", "result.json", "outbox", "inbox"];

/// Protected roots that non-`judge-build` legs must never match in `editable` or edit at runtime
/// (Spec 03 §12.3 rule 12, S1, M5-T10).
pub const PROTECTED_EDITABLE_ROOTS: &[&str] = &["judge", "anchors", "audit", "act", "observe"];

include!(concat!(env!("OUT_DIR"), "/verdict_rule_hashes.rs"));

/// Allowed values for `<step>.needs` (`docs/spec/03-pack-interface.md` §3).
const ALLOWED_NEEDS: &[&str] = &["none", "toolchain", "any_gpu", "evaluator"];

/// Allowed values for `[[stage]].needs` (`docs/spec/03-pack-interface.md` §12.1).
const ALLOWED_STAGE_NEEDS: &[&str] = &[
    "none",
    "toolchain",
    "any_gpu",
    "evaluator",
    "graders",
    "owner",
    "world",
];

/// Allowed values for `run.needs` (`docs/spec/03-pack-interface.md` §2.4 rule 3).
const ALLOWED_RUN_NEEDS: &[&str] = &["evaluator", "none"];

/// Core allow-list for `act types` `does` field (`docs/spec/11-goals-and-judges.md` §11.5, Spec 03 §11).
pub const ALLOWED_ACT_DOES: &[&str] = &["submit", "publish", "edit_own", "remove_own"];

/// Core permanently forbidden action classes (`docs/spec/11-goals-and-judges.md` §11.5).
/// A charter may add to forbidden types and can never remove from this list.
pub const FORBIDDEN_ACTION_CLASSES: &[&str] = &[
    "bought_engagement",
    "automated_engagement",
    "other_accounts",
    "impersonation",
    "metric_write",
    "unattested_interface",
];

fn default_score_direction() -> String {
    "higher".to_string()
}

fn default_clock() -> String {
    "real".to_string()
}

fn default_judge_kind() -> String {
    "program".to_string()
}

/// Top-level `pack.toml` schema (`docs/spec/03-pack-interface.md` §2.2 & §12.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackManifest {
    pub editable: Vec<String>,
    pub pack: PackMeta,
    pub build: StepConfig,
    pub check: StepConfig,
    pub run: StepConfig,
    pub official: OfficialConfig,
    pub protocol: ProtocolConfig,
    pub verdict: VerdictConfig,
    #[serde(default)]
    pub counters: Option<CountersConfig>,
    #[serde(default)]
    pub blind_spot: Vec<BlindSpot>,
    pub export: ExportConfig,
    #[serde(default)]
    pub judge: Option<JudgeConfig>,
    #[serde(default)]
    pub stage: Vec<PackStageConfig>,
    #[serde(default)]
    pub act: Option<ActConfig>,
    #[serde(default)]
    pub observe: Option<ObserveConfig>,
}

/// `[pack]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackMeta {
    pub name: String,
    #[serde(default = "default_score_direction")]
    pub score_direction: String,
    #[serde(default)]
    pub unit: Option<String>,
    pub source: String,
    pub contract: String,
    pub rules: String,
    #[serde(default)]
    pub subsystems: Vec<String>,
}

/// `[build]`, `[check]`, and `[run]` tables.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StepConfig {
    pub cmd: String,
    pub needs: String,
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

/// `[official]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OfficialConfig {
    pub cmd: String,
    pub max_in_flight: u32,
    #[serde(default)]
    pub min_seconds_between_calls: Option<u64>,
}

/// `[protocol]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProtocolConfig {
    pub version: u64,
    pub rounds: u32,
    pub lead_in: u32,
    #[serde(deserialize_with = "de_f64_or_int")]
    pub start_age_s: f64,
    #[serde(deserialize_with = "de_f64_or_int")]
    pub age_tolerance_s: f64,
    #[serde(default, deserialize_with = "de_opt_f64_or_int")]
    pub start_temp_max_c: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_or_int")]
    pub gate_timeout_s: Option<f64>,
    #[serde(default = "default_clock")]
    pub clock: String,
}

/// `[verdict]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VerdictConfig {
    #[serde(deserialize_with = "de_f64_or_int")]
    pub smallest_gain: f64,
    #[serde(deserialize_with = "de_f64_or_int")]
    pub planned_job_error: f64,
}

fn de_f64_or_int<'de, D>(deserializer: D) -> std::result::Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;
    impl serde::de::Visitor<'_> for Visitor {
        type Value = f64;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a float or integer")
        }
        fn visit_f64<E>(self, v: f64) -> std::result::Result<f64, E> {
            Ok(v)
        }
        fn visit_i64<E>(self, v: i64) -> std::result::Result<f64, E> {
            Ok(v as f64)
        }
        fn visit_u64<E>(self, v: u64) -> std::result::Result<f64, E> {
            Ok(v as f64)
        }
    }
    deserializer.deserialize_any(Visitor)
}

fn de_opt_f64_or_int<'de, D>(deserializer: D) -> std::result::Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptVisitor;
    impl<'de> serde::de::Visitor<'de> for OptVisitor {
        type Value = Option<f64>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional float or integer")
        }
        fn visit_none<E>(self) -> std::result::Result<Option<f64>, E> {
            Ok(None)
        }
        fn visit_some<D2>(self, d: D2) -> std::result::Result<Option<f64>, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            de_f64_or_int(d).map(Some)
        }
        fn visit_f64<E>(self, v: f64) -> std::result::Result<Option<f64>, E> {
            Ok(Some(v))
        }
        fn visit_i64<E>(self, v: i64) -> std::result::Result<Option<f64>, E> {
            Ok(Some(v as f64))
        }
        fn visit_u64<E>(self, v: u64) -> std::result::Result<Option<f64>, E> {
            Ok(Some(v as f64))
        }
    }
    deserializer.deserialize_option(OptVisitor)
}

/// `[counters]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CountersConfig {
    #[serde(default)]
    pub standing: Vec<String>,
}

/// `[[blind_spot]]` entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BlindSpot {
    pub id: String,
    pub text: String,
}

/// `[export]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExportConfig {
    pub allow: Vec<String>,
    #[serde(default)]
    pub notes_template: Option<String>,
}

/// `[judge]` table (D57 / M0-12 / M5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct JudgeConfig {
    #[serde(default = "default_judge_kind")]
    pub kind: String,
    #[serde(default)]
    pub lock: Option<String>,
    #[serde(default)]
    pub editable: Vec<String>,
}

/// `[[stage]]` entry in `pack.toml` (`docs/spec/03-pack-interface.md` §12.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackStageConfig {
    pub id: String,
    #[serde(rename = "type")]
    pub stage_type: String,
    pub part: String,
    #[serde(default)]
    pub cmd: Option<String>,
    #[serde(default)]
    pub decides: bool,
    pub needs: String,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default, deserialize_with = "de_opt_f64_or_int")]
    pub max_loss: Option<f64>,
    #[serde(default)]
    pub cost: Option<toml::Value>,
    #[serde(default)]
    pub delay_s: Option<u64>,
}

/// Optional `[act]` table (`docs/spec/03-pack-interface.md` §11 & §12.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ActConfig {
    pub cmd: String,
}

/// Optional `[observe]` table (`docs/spec/03-pack-interface.md` §11 & §12.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ObserveConfig {
    pub cmd: String,
    #[serde(default)]
    pub min_seconds_between_calls: Option<u64>,
}

/// One validated action type reported by `./act types` (`docs/spec/03-pack-interface.md` §11).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActTypeInfo {
    #[serde(rename = "type")]
    pub action_type: String,
    pub does: String,
    #[serde(default)]
    pub modes: Vec<String>,
}

/// A validated pack loaded from disk.
#[derive(Debug, Clone)]
pub struct Pack {
    pub dir: PathBuf,
    pub manifest: PackManifest,
    pub judge_kind: String,
    pub judge_lock: String,
    pub pack_hash: String,
    pub build_path: PathBuf,
    pub check_path: PathBuf,
    pub run_path: PathBuf,
    pub official_path: PathBuf,
    pub act_path: Option<PathBuf>,
    pub observe_path: Option<PathBuf>,
    pub act_types: Vec<ActTypeInfo>,
    pub source_dir: PathBuf,
}

impl Pack {
    /// Loads and strictly validates a pack from `pack_dir`, supporting M0 `program` packs
    /// as well as M5 `pairwise` and `blocks` packs (`03-pack-interface.md` §2.4 & §12.3).
    ///
    /// - Enforces rules 8–12 of Spec 03 §12.3 (`[[stage]]`, `[act]`/`[observe]`,
    ///   `act types` allow-list & forbidden classes, `judge.lock` disk verification,
    ///   and `judge/**`/`anchors/**`/`audit/**` separation from `editable`).
    /// - For `kind != "program"` with no `[[stage]]` table, refuses with
    ///   `unsupported judge kind` (both Spec 03 §12.3 rule 8 and M0 backward compatibility).
    pub fn load(pack_dir: &Path, verdict_rule_paths: Option<&[PathBuf]>) -> Result<Self> {
        Self::load_inner(pack_dir, verdict_rule_paths, false)
    }

    /// Loads a pack in strict M0-only mode (refuses any `judge.kind != "program"` even with stages).
    pub fn load_m0(pack_dir: &Path, verdict_rule_paths: Option<&[PathBuf]>) -> Result<Self> {
        Self::load_inner(pack_dir, verdict_rule_paths, true)
    }

    fn load_inner(
        pack_dir: &Path,
        verdict_rule_paths: Option<&[PathBuf]>,
        m0_only: bool,
    ) -> Result<Self> {
        let pack_dir = fs::canonicalize(pack_dir).map_err(|e| HxCoreError::io_path(pack_dir, e))?;
        let pack_dir = pack_dir.as_path();
        let pack_toml_path = pack_dir.join("pack.toml");
        let raw_toml = fs::read_to_string(&pack_toml_path)
            .map_err(|e| HxCoreError::io_path(&pack_toml_path, e))?;

        let manifest: PackManifest = toml::from_str(&raw_toml)?;

        validate_manifest(&manifest)?;

        let judge_kind = manifest
            .judge
            .as_ref()
            .map(|j| j.kind.clone())
            .unwrap_or_else(|| "program".to_string());

        if m0_only && judge_kind != "program" {
            return Err(HxCoreError::PackValidation(format!(
                "unsupported judge kind '{judge_kind}': M0 accepts only 'program' (D57)"
            )));
        }
        if !matches!(judge_kind.as_str(), "program" | "pairwise" | "blocks") {
            return Err(HxCoreError::PackValidation(format!(
                "unsupported judge kind '{judge_kind}': expected 'program', 'pairwise', or 'blocks'"
            )));
        }
        // Spec 03 §12.3 rule 8 (and M0 backward compatibility): non-program packs require `[[stage]]`.
        if judge_kind != "program" && manifest.stage.is_empty() {
            return Err(HxCoreError::PackValidation(format!(
                "unsupported judge kind '{judge_kind}': pairwise/blocks packs require [[stage]] with one working deciding metric (Spec 03 §12.3 rule 8)"
            )));
        }

        // Spec 03 §12.3 rule 8: validate stages when declared (including stage `cmd` path safety).
        validate_pack_stages(pack_dir, &judge_kind, &manifest.stage)?;

        // Spec 03 §12.3 rule 12: refuse `judge/**`, `anchors/**`, `audit/**`, `judge.editable`,
        // `act`, or `observe` in `editable` (M5-T10).
        validate_editable_separation(&manifest)?;

        // Validate executables exist, are regular files, and are executable (0o111).
        let build_path = resolve_executable(pack_dir, "build", &manifest.build.cmd)?;
        let check_path = resolve_executable(pack_dir, "check", &manifest.check.cmd)?;
        let run_path = resolve_executable(pack_dir, "run", &manifest.run.cmd)?;
        let official_path = resolve_executable(pack_dir, "official", &manifest.official.cmd)?;

        // Spec 03 §12.3 rule 9: optional `[act]` and `[observe]` executables; mandatory when
        // any stage needs `world` or kind is `blocks`.
        let needs_world =
            judge_kind == "blocks" || manifest.stage.iter().any(|s| s.needs == "world");
        let act_path = match &manifest.act {
            Some(a) => Some(resolve_executable(pack_dir, "act", &a.cmd)?),
            None if needs_world => {
                return Err(HxCoreError::PackValidation(
                    "pack with world stage or kind 'blocks' requires [act] executable (Spec 03 §12.3 rule 9)"
                        .to_string(),
                ));
            }
            None => None,
        };
        let observe_path = match &manifest.observe {
            Some(o) => Some(resolve_executable(pack_dir, "observe", &o.cmd)?),
            None if needs_world => {
                return Err(HxCoreError::PackValidation(
                    "pack with world stage or kind 'blocks' requires [observe] executable (Spec 03 §12.3 rule 9)"
                        .to_string(),
                ));
            }
            None => None,
        };

        // Spec 03 §12.3 rule 10: validate `act types` against core allow-list & forbidden classes (M5-T19).
        let act_types = match &act_path {
            Some(ap) => load_and_validate_act_types(ap, pack_dir)?,
            None => Vec::new(),
        };

        // Validate source tree root does not contain reserved names (01-architecture.md §7.2).
        let source_dir =
            resolve_relative_pack_path(pack_dir, "pack.source", &manifest.pack.source)?;
        if source_dir.exists() {
            if !source_dir.is_dir() {
                return Err(HxCoreError::PackValidation(format!(
                    "pack.source is not a directory: {}",
                    source_dir.display()
                )));
            }
            for entry in
                fs::read_dir(&source_dir).map_err(|e| HxCoreError::io_path(&source_dir, e))?
            {
                let entry = entry.map_err(|e| HxCoreError::io_path(&source_dir, e))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if RESERVED_ROOT_NAMES.contains(&name.as_str()) {
                    return Err(HxCoreError::PackValidation(format!(
                        "source tree root contains reserved name '{name}'"
                    )));
                }
            }
        }

        let computed_program_lock = compute_judge_lock(
            &manifest.protocol,
            &manifest.verdict,
            &check_path,
            &run_path,
            verdict_rule_paths,
        )?;

        // Spec 03 §12.3 rule 11: verify `judge.lock` against files on disk (`lock_mismatch`, M5-T10).
        let judge_lock = verify_judge_lock_on_disk(
            pack_dir,
            &judge_kind,
            &manifest,
            &computed_program_lock,
            verdict_rule_paths,
            &check_path,
            &run_path,
            act_path.as_deref(),
            observe_path.as_deref(),
        )?;

        let pack_hash = compute_pack_hash(
            raw_toml.as_bytes(),
            &build_path,
            &check_path,
            &run_path,
            &official_path,
        )?;

        Ok(Self {
            dir: pack_dir.to_path_buf(),
            manifest,
            judge_kind,
            judge_lock,
            pack_hash,
            build_path,
            check_path,
            run_path,
            official_path,
            act_path,
            observe_path,
            act_types,
            source_dir,
        })
    }

    /// Returns every path in `changed_paths` that is NOT permitted by `editable`
    /// or that violates path-safety / reserved-root-name rules.
    ///
    /// An empty return vector means every changed path is allowed.
    pub fn check_editable_paths(&self, changed_paths: &[String]) -> Vec<String> {
        find_disallowed_paths(changed_paths, &self.manifest.editable)
    }

    /// The path of a planter, a gate or a tripwire that the harness may run itself: a program of
    /// the pack that no leg may write (`11-goals-and-judges.md` §7.1). Otherwise why it is not run.
    pub fn own_program(&self, cmd: &str) -> std::result::Result<PathBuf, String> {
        let rel = normalize_pack_rel_path(cmd);
        let (path, _) = resolve_safe_pack_file(&self.dir, "cmd", cmd.trim(), true)
            .map_err(|_| format!("'{rel}' is not a program of the pack"))?;
        self.not_editable(&rel)?;
        Ok(path)
    }

    /// The folder that makes a planted case when it is laid over the source tree, under the same
    /// rule as [`Pack::own_program`]. `None` when `rel` is not a folder of the pack.
    pub fn own_overlay(&self, rel: &str) -> Option<std::result::Result<PathBuf, String>> {
        let rel = normalize_pack_rel_path(rel);
        let dir = self.dir.join(&rel);
        validate_relative_path_str("made_by", &rel).ok()?;
        if !fs::symlink_metadata(&dir).ok()?.is_dir() {
            return None;
        }
        let mut open = vec![rel.clone()];
        while let Some(at) = open.pop() {
            for entry in fs::read_dir(self.dir.join(&at)).ok()?.flatten() {
                let path = format!("{at}/{}", entry.file_name().to_string_lossy());
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    open.push(path);
                } else if let Err(why) = self.not_editable(&path) {
                    return Some(Err(why));
                }
            }
        }
        Some(Ok(dir))
    }

    /// Whether a leg may write this file of the pack (`judge.editable`). Without regard to case: some
    /// file systems read `Judge/x` and `judge/x` as one file.
    pub fn is_editable_by_a_leg(&self, rel: &str) -> bool {
        let lower = |s: &str| s.to_lowercase();
        let mut editable = self.manifest.judge.iter().flat_map(|j| &j.editable);
        editable.any(|pat| glob_matches(&lower(pat), &lower(rel)))
    }

    fn not_editable(&self, rel: &str) -> std::result::Result<(), String> {
        if self.is_editable_by_a_leg(rel) {
            return Err(format!(
                "'{rel}' matches judge.editable, so a leg can write it; it is not run"
            ));
        }
        Ok(())
    }

    /// Returns every path in `paths` that is NOT permitted by `export.allow`
    /// or that violates path-safety / reserved-root-name rules.
    pub fn check_export_paths(&self, paths: &[String]) -> Vec<String> {
        find_disallowed_paths(paths, &self.manifest.export.allow)
    }

    /// Validates rule 5 of `03-pack-interface.md` §2.4:
    /// `protocol.version` must change if any field of `[protocol]` changed since the last load.
    pub fn validate_protocol_change(&self, previous: &ProtocolConfig) -> Result<()> {
        if &self.manifest.protocol != previous && self.manifest.protocol.version == previous.version
        {
            return Err(HxCoreError::PackValidation(format!(
                "protocol fields changed without raising protocol.version (still {})",
                self.manifest.protocol.version
            )));
        }
        Ok(())
    }

    /// Returns `true` if `id` is listed in `[[blind_spot]]`.
    pub fn has_blind_spot(&self, id: &str) -> bool {
        self.manifest.blind_spot.iter().any(|b| b.id == id)
    }
}

fn validate_manifest(m: &PackManifest) -> Result<()> {
    // pack.name: [a-z0-9-]+
    if m.pack.name.is_empty()
        || !m
            .pack
            .name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(HxCoreError::PackValidation(format!(
            "invalid pack.name '{}': must match [a-z0-9-]+",
            m.pack.name
        )));
    }

    if !matches!(m.pack.score_direction.as_str(), "higher" | "lower") {
        return Err(HxCoreError::PackValidation(format!(
            "invalid pack.score_direction '{}': expected 'higher' or 'lower'",
            m.pack.score_direction
        )));
    }

    validate_relative_path_str("pack.source", &m.pack.source)?;
    validate_relative_path_str("pack.contract", &m.pack.contract)?;
    validate_relative_path_str("pack.rules", &m.pack.rules)?;

    // editable patterns
    if m.editable.is_empty() {
        return Err(HxCoreError::PackValidation(
            "editable list must not be empty".to_string(),
        ));
    }
    for pat in &m.editable {
        validate_glob_pattern("editable", pat)?;
    }

    // export.allow patterns
    if m.export.allow.is_empty() {
        return Err(HxCoreError::PackValidation(
            "export.allow must not be empty".to_string(),
        ));
    }
    for pat in &m.export.allow {
        validate_glob_pattern("export.allow", pat)?;
    }

    // step needs
    validate_step("build", &m.build, ALLOWED_NEEDS)?;
    validate_step("check", &m.check, ALLOWED_NEEDS)?;
    validate_step("run", &m.run, ALLOWED_RUN_NEEDS)?;

    if m.official.cmd.trim().is_empty() {
        return Err(HxCoreError::PackValidation(
            "official.cmd must not be empty".to_string(),
        ));
    }

    // protocol
    if m.protocol.version == 0 {
        return Err(HxCoreError::PackValidation(
            "protocol.version must be >= 1".to_string(),
        ));
    }
    if m.protocol.rounds == 0 {
        return Err(HxCoreError::PackValidation(
            "protocol.rounds must be >= 1".to_string(),
        ));
    }
    // A timed run goes there and back (D20), so a job of a program judge has pairs of rounds.
    if m.judge.as_ref().is_none_or(|j| j.kind == "program") && !m.protocol.rounds.is_multiple_of(2)
    {
        return Err(HxCoreError::PackValidation(format!(
            "protocol.rounds must be a positive even integer, got {}",
            m.protocol.rounds
        )));
    }
    if !m.protocol.start_age_s.is_finite() || m.protocol.start_age_s < 0.0 {
        return Err(HxCoreError::PackValidation(
            "protocol.start_age_s must be finite and >= 0".to_string(),
        ));
    }
    if !m.protocol.age_tolerance_s.is_finite() || m.protocol.age_tolerance_s < 0.0 {
        return Err(HxCoreError::PackValidation(
            "protocol.age_tolerance_s must be finite and >= 0".to_string(),
        ));
    }
    if let Some(temp) = m.protocol.start_temp_max_c {
        if !temp.is_finite() {
            return Err(HxCoreError::PackValidation(
                "protocol.start_temp_max_c must be finite".to_string(),
            ));
        }
        match m.protocol.gate_timeout_s {
            Some(g) if g.is_finite() && g > 0.0 => {}
            _ => {
                return Err(HxCoreError::PackValidation(
                    "protocol.gate_timeout_s (> 0) is required when start_temp_max_c is set"
                        .to_string(),
                ));
            }
        }
    }
    if !matches!(m.protocol.clock.as_str(), "real" | "virtual") {
        return Err(HxCoreError::PackValidation(format!(
            "invalid protocol.clock '{}': expected 'real' or 'virtual'",
            m.protocol.clock
        )));
    }

    // verdict
    if !m.verdict.smallest_gain.is_finite() || m.verdict.smallest_gain < 0.0 {
        return Err(HxCoreError::PackValidation(
            "verdict.smallest_gain must be finite and >= 0".to_string(),
        ));
    }
    if !m.verdict.planned_job_error.is_finite() || m.verdict.planned_job_error < 0.0 {
        return Err(HxCoreError::PackValidation(
            "verdict.planned_job_error must be finite and >= 0".to_string(),
        ));
    }

    // blind_spot ids unique & non-empty
    let mut seen_spots = std::collections::BTreeSet::new();
    for spot in &m.blind_spot {
        if spot.id.trim().is_empty() || spot.text.trim().is_empty() {
            return Err(HxCoreError::PackValidation(
                "blind_spot entries require non-empty id and text".to_string(),
            ));
        }
        if !seen_spots.insert(spot.id.as_str()) {
            return Err(HxCoreError::PackValidation(format!(
                "duplicate blind_spot id '{}'",
                spot.id
            )));
        }
    }

    Ok(())
}

fn validate_step(name: &str, step: &StepConfig, allowed_needs: &[&str]) -> Result<()> {
    if step.cmd.trim().is_empty() {
        return Err(HxCoreError::PackValidation(format!(
            "{name}.cmd must not be empty"
        )));
    }
    if !allowed_needs.contains(&step.needs.as_str()) {
        return Err(HxCoreError::PackValidation(format!(
            "invalid {name}.needs '{}': allowed values are {}",
            step.needs,
            allowed_needs.join(", ")
        )));
    }
    Ok(())
}

fn validate_relative_path_str(field: &str, p: &str) -> Result<()> {
    if p.trim().is_empty() {
        return Err(HxCoreError::PackValidation(format!(
            "{field} must not be empty"
        )));
    }
    if p.contains('\0') {
        return Err(HxCoreError::PackValidation(format!(
            "{field} contains NUL byte"
        )));
    }
    let path = Path::new(p);
    if path.is_absolute() {
        return Err(HxCoreError::PackValidation(format!(
            "{field} must be a relative path: '{p}'"
        )));
    }
    for comp in path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(HxCoreError::PackValidation(format!(
                "{field} must not contain '..' or root prefix: '{p}'"
            )));
        }
    }
    Ok(())
}

fn resolve_relative_pack_path(pack_dir: &Path, field: &str, rel: &str) -> Result<PathBuf> {
    validate_relative_path_str(field, rel)?;
    Ok(pack_dir.join(rel))
}

fn normalize_pack_rel_path(rel: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in rel.trim().split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        parts.push(seg);
    }
    parts.join("/")
}

/// Resolves `rel` strictly inside `pack_dir`, enforcing:
/// - relative path only, no NUL, no backslash, no `..`, no root/prefix;
/// - zero symbolic links on any intermediate or leaf component (`symlink_metadata`);
/// - canonical path containment inside `pack_dir`;
/// - regular file (and `0o111` executable bit when `require_executable` is true).
pub(crate) fn resolve_safe_pack_file(
    pack_dir: &Path,
    field: &str,
    rel: &str,
    require_executable: bool,
) -> Result<(PathBuf, fs::Metadata)> {
    validate_relative_path_str(field, rel)?;
    if rel.contains('\\') {
        return Err(HxCoreError::PackValidation(format!(
            "{field} must use forward slashes only: '{rel}'"
        )));
    }

    let canon_pack = fs::canonicalize(pack_dir).map_err(|e| HxCoreError::io_path(pack_dir, e))?;

    // Walk every component from `pack_dir` downward and refuse any symlink.
    let mut cur = pack_dir.to_path_buf();
    let mut comp_count = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(part) => {
                comp_count += 1;
                cur.push(part);
                let lmeta = fs::symlink_metadata(&cur).map_err(|_| {
                    HxCoreError::PackValidation(format!(
                        "{field} path not found: {}",
                        cur.display()
                    ))
                })?;
                if lmeta.file_type().is_symlink() {
                    return Err(HxCoreError::PackValidation(format!(
                        "{field} must not traverse or point to a symlink: '{rel}'"
                    )));
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HxCoreError::PackValidation(format!(
                    "{field} must not contain '..' or root prefix: '{rel}'"
                )));
            }
        }
    }
    if comp_count == 0 {
        return Err(HxCoreError::PackValidation(format!(
            "{field} must point to a file inside pack_dir: '{rel}'"
        )));
    }

    let meta = fs::symlink_metadata(&cur).map_err(|_| {
        HxCoreError::PackValidation(format!("{field} file not found: {}", cur.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(HxCoreError::PackValidation(format!(
            "{field} must not be a symbolic link: '{rel}'"
        )));
    }
    if !meta.is_file() {
        return Err(HxCoreError::PackValidation(format!(
            "{field} is not a regular file: {}",
            cur.display()
        )));
    }
    let canon_target = fs::canonicalize(&cur).map_err(|e| HxCoreError::io_path(&cur, e))?;
    if !canon_target.starts_with(&canon_pack) {
        return Err(HxCoreError::PackValidation(format!(
            "{field} escapes pack directory: '{rel}'"
        )));
    }
    if require_executable && !is_executable_metadata(&meta) {
        return Err(HxCoreError::PackValidation(format!(
            "{field} file is not executable (missing 0o111 permission): {}",
            cur.display()
        )));
    }
    Ok((cur, meta))
}

fn resolve_executable(pack_dir: &Path, step_name: &str, cmd: &str) -> Result<PathBuf> {
    let field = format!("{step_name}.cmd");
    let (path, _) = resolve_safe_pack_file(pack_dir, &field, cmd, true)?;
    Ok(path)
}

fn validate_glob_pattern(field: &str, pat: &str) -> Result<()> {
    let trimmed = pat.trim();
    if trimmed.is_empty() {
        return Err(HxCoreError::PackValidation(format!(
            "{field} contains an empty pattern"
        )));
    }
    if trimmed.starts_with('/') || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(HxCoreError::PackValidation(format!(
            "{field} pattern '{pat}' must be a relative forward-slash pattern"
        )));
    }
    let normalized = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let segments: Vec<&str> = normalized.split('/').collect();
    for seg in &segments {
        if *seg == ".." {
            return Err(HxCoreError::PackValidation(format!(
                "{field} pattern '{pat}' must not contain '..'"
            )));
        }
    }
    if let Some(&first) = segments.first() {
        if first == "**" {
            return Err(HxCoreError::PackValidation(format!(
                "{field} pattern '{pat}' must not start with '**' (would match reserved/protected roots)"
            )));
        }
        for reserved in RESERVED_ROOT_NAMES {
            if segment_matches(first, reserved) {
                return Err(HxCoreError::PackValidation(format!(
                    "{field} pattern '{pat}' matches reserved root name '{reserved}'"
                )));
            }
        }
    }
    Ok(())
}

/// Validates `[[stage]]` entries in `pack.toml` (`03-pack-interface.md` §12.3 rule 8).
fn validate_pack_stages(
    pack_dir: &Path,
    judge_kind: &str,
    stages: &[PackStageConfig],
) -> Result<()> {
    if stages.is_empty() {
        return Ok(());
    }
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut working_deciding_count = 0usize;
    for st in stages {
        if st.id.trim().is_empty() {
            return Err(HxCoreError::PackValidation(
                "stage.id must not be empty".to_string(),
            ));
        }
        if !seen_ids.insert(st.id.as_str()) {
            return Err(HxCoreError::PackValidation(format!(
                "duplicate stage id '{}'",
                st.id
            )));
        }
        if !matches!(
            st.stage_type.as_str(),
            "gate" | "detector" | "metric" | "counter" | "tripwire"
        ) {
            return Err(HxCoreError::PackValidation(format!(
                "invalid stage.type '{}' on stage '{}'",
                st.stage_type, st.id
            )));
        }
        if !matches!(st.part.as_str(), "working" | "audit") {
            return Err(HxCoreError::PackValidation(format!(
                "invalid stage.part '{}' on stage '{}'",
                st.part, st.id
            )));
        }
        if !ALLOWED_STAGE_NEEDS.contains(&st.needs.as_str()) {
            return Err(HxCoreError::PackValidation(format!(
                "invalid stage.needs '{}' on stage '{}'",
                st.needs, st.id
            )));
        }
        if let Some(ref cmd) = st.cmd {
            let trimmed = cmd.trim();
            if trimmed.is_empty() {
                return Err(HxCoreError::PackValidation(format!(
                    "stage '{}' cmd must not be empty when specified",
                    st.id
                )));
            }
            let _ =
                resolve_safe_pack_file(pack_dir, &format!("stage.{}.cmd", st.id), trimmed, true)?;
        }
        if st.decides {
            if st.part != "working" || st.stage_type != "metric" {
                return Err(HxCoreError::PackValidation(format!(
                    "stage '{}' with decides=true must have part='working' and type='metric'",
                    st.id
                )));
            }
            if matches!(judge_kind, "program" | "blocks") && st.needs == "graders" {
                return Err(HxCoreError::PackValidation(format!(
                    "deciding stage '{}' under kind '{judge_kind}' must not need 'graders'",
                    st.id
                )));
            }
            working_deciding_count += 1;
        }
    }
    if working_deciding_count != 1 {
        return Err(HxCoreError::PackValidation(format!(
            "expected exactly 1 working metric stage with decides=true, found {working_deciding_count} (Spec 03 §12.3 rule 8)"
        )));
    }
    Ok(())
}

/// Validates rule 12 of `03-pack-interface.md` §12.3 (M5-T10):
/// no pattern in `pack.toml`'s `editable` may have a first segment matching any protected root
/// (`judge`, `anchors`, `audit`, `act`, `observe`, `RESERVED_ROOT_NAMES`, `**`, or any root of
/// `judge.editable`, `act.cmd`, or `observe.cmd`).
pub(crate) fn editable_pattern_hits_protected_root(
    pat: &str,
    extra_protected_roots: &[String],
) -> Option<String> {
    let trimmed = pat.trim().trim_start_matches("./");
    let first = trimmed.split('/').next().unwrap_or("");
    if first == "**" {
        return Some("**".to_string());
    }
    for root in PROTECTED_EDITABLE_ROOTS
        .iter()
        .chain(RESERVED_ROOT_NAMES.iter())
    {
        if segment_matches(first, root) {
            return Some((*root).to_string());
        }
    }
    for root in extra_protected_roots {
        if !root.is_empty() && segment_matches(first, root) {
            return Some(root.clone());
        }
    }
    None
}

fn validate_editable_separation(m: &PackManifest) -> Result<()> {
    let mut extra_protected_roots: Vec<String> = Vec::new();
    let mut extra_protected_paths: Vec<String> = Vec::new();

    if let Some(ref j) = m.judge {
        for jp in &j.editable {
            let norm = normalize_pack_rel_path(jp);
            if let Some(first) = norm.split('/').next() {
                if !first.is_empty() && !first.contains('*') && !first.contains('?') {
                    extra_protected_roots.push(first.to_string());
                }
            }
            if !norm.is_empty() {
                extra_protected_paths.push(norm);
            }
        }
    }
    if let Some(ref a) = m.act {
        let norm = normalize_pack_rel_path(&a.cmd);
        if let Some(first) = norm.split('/').next() {
            if !first.is_empty() {
                extra_protected_roots.push(first.to_string());
            }
        }
        if !norm.is_empty() {
            extra_protected_paths.push(norm);
        }
    }
    if let Some(ref o) = m.observe {
        let norm = normalize_pack_rel_path(&o.cmd);
        if let Some(first) = norm.split('/').next() {
            if !first.is_empty() {
                extra_protected_roots.push(first.to_string());
            }
        }
        if !norm.is_empty() {
            extra_protected_paths.push(norm);
        }
    }

    for pat in &m.editable {
        if let Some(hit) = editable_pattern_hits_protected_root(pat, &extra_protected_roots) {
            return Err(HxCoreError::PackValidation(format!(
                "editable pattern '{pat}' matches protected judge/anchor/audit/actuator root '{hit}' (Spec 03 §12.3 rule 12, M5-T10)"
            )));
        }
        for protected_path in &extra_protected_paths {
            if glob_matches(pat, protected_path) {
                return Err(HxCoreError::PackValidation(format!(
                    "editable pattern '{pat}' matches protected path '{protected_path}' (Spec 03 §12.3 rule 12, M5-T10)"
                )));
            }
        }
    }
    Ok(())
}

/// Executes `./act types` with a stripped environment (`.env_clear()` + allow-list)
/// and enforces Spec 03 §12.3 rule 10 & Spec 11 §11.5 (M5-T19):
/// every action type must declare a `does` value from `ALLOWED_ACT_DOES`, never missing
/// and never a forbidden class.
fn load_and_validate_act_types(act_path: &Path, pack_dir: &Path) -> Result<Vec<ActTypeInfo>> {
    let out = Command::new(act_path)
        .arg("types")
        .current_dir(pack_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )
        .env("LANG", "C.UTF-8")
        .env("TZ", "UTC")
        .env("HX_PACK_DIR", pack_dir)
        .output()
        .map_err(|e| HxCoreError::io_path(act_path, e))?;
    if !out.status.success() {
        return Err(HxCoreError::PackValidation(format!(
            "act types exited with status {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let val: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        HxCoreError::PackValidation(format!("act types returned invalid JSON: {e}"))
    })?;
    let types_arr = val.get("types").and_then(Value::as_array).ok_or_else(|| {
        HxCoreError::PackValidation("act types JSON missing 'types' array".to_string())
    })?;

    let mut result = Vec::with_capacity(types_arr.len());
    for entry in types_arr {
        let action_type = entry
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HxCoreError::PackValidation("act types entry missing non-empty 'type'".to_string())
            })?;
        let does = entry
            .get("does")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HxCoreError::PackValidation(format!(
                    "act type '{action_type}' missing required 'does' field (Spec 03 §12.3 rule 10)"
                ))
            })?;

        if FORBIDDEN_ACTION_CLASSES.contains(&does) {
            return Err(HxCoreError::PackValidation(format!(
                "act type '{action_type}' refused: forbidden class '{does}' (Spec 11 §11.5, M5-T19)"
            )));
        }
        if !ALLOWED_ACT_DOES.contains(&does) {
            return Err(HxCoreError::PackValidation(format!(
                "act type '{action_type}' refused: 'does' = '{does}' is not in allow-list {:?} (Spec 03 §12.3 rule 10)",
                ALLOWED_ACT_DOES
            )));
        }

        let modes: Vec<String> = entry
            .get("modes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        result.push(ActTypeInfo {
            action_type: action_type.to_string(),
            does: does.to_string(),
            modes,
        });
    }
    Ok(result)
}

/// Verifies `judge.lock` against files on disk (`03-pack-interface.md` §12.3 rule 11, M5-T10).
#[allow(clippy::too_many_arguments)]
fn verify_judge_lock_on_disk(
    pack_dir: &Path,
    judge_kind: &str,
    manifest: &PackManifest,
    computed_program_lock: &str,
    verdict_rule_paths: Option<&[PathBuf]>,
    check_path: &Path,
    run_path: &Path,
    act_path: Option<&Path>,
    observe_path: Option<&Path>,
) -> Result<String> {
    let declared_lock = manifest.judge.as_ref().and_then(|j| j.lock.as_deref());

    // Compute default lock covering `judge_kind`, `check`, `run`, `act`, `observe`, and `[[stage]]`
    // for non-program packs (keeping M0-M4 `program` packs bit-identical to `computed_program_lock`).
    let default_lock = if judge_kind == "program"
        && act_path.is_none()
        && observe_path.is_none()
        && manifest.stage.is_empty()
    {
        computed_program_lock.to_string()
    } else {
        let rule_hashes = hash_verdict_rule_sources(verdict_rule_paths)?;
        let check_bytes = fs::read(check_path).map_err(|e| HxCoreError::io_path(check_path, e))?;
        let run_bytes = fs::read(run_path).map_err(|e| HxCoreError::io_path(run_path, e))?;
        let act_hash = match act_path {
            Some(p) => Some(sha256_hex(
                &fs::read(p).map_err(|e| HxCoreError::io_path(p, e))?,
            )),
            None => None,
        };
        let observe_hash = match observe_path {
            Some(p) => Some(sha256_hex(
                &fs::read(p).map_err(|e| HxCoreError::io_path(p, e))?,
            )),
            None => None,
        };
        let mut stage_hashes: BTreeMap<String, String> = BTreeMap::new();
        for st in &manifest.stage {
            if let Some(ref cmd) = st.cmd {
                let (full, _) = resolve_safe_pack_file(
                    pack_dir,
                    &format!("stage.{}.cmd", st.id),
                    cmd.trim(),
                    true,
                )?;
                let bytes = fs::read(&full).map_err(|e| HxCoreError::io_path(&full, e))?;
                stage_hashes.insert(st.id.clone(), sha256_hex(&bytes));
            }
        }
        let lock_object = json!({
            "v": 1,
            "judge_kind": judge_kind,
            "verdict_rule_hashes": rule_hashes,
            "protocol": serde_json::to_value(&manifest.protocol)?,
            "verdict": serde_json::to_value(&manifest.verdict)?,
            "check_sha256": sha256_hex(&check_bytes),
            "run_sha256": sha256_hex(&run_bytes),
            "act_sha256": act_hash,
            "observe_sha256": observe_hash,
            "stage_hashes": stage_hashes,
        });
        sha256_hex(to_canonical_json(&lock_object)?.as_bytes())
    };

    let Some(expected) = declared_lock.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default_lock);
    };

    let lock_file = pack_dir.join("judge.lock.json");
    if lock_file.exists() {
        let (safe_lock_file, _) =
            resolve_safe_pack_file(pack_dir, "judge.lock.json", "judge.lock.json", false)?;
        let raw = fs::read_to_string(&safe_lock_file)
            .map_err(|e| HxCoreError::io_path(&safe_lock_file, e))?;
        let lock_obj: crate::judge_plan::JudgeLock = serde_json::from_str(&raw).map_err(|e| {
            HxCoreError::PackValidation(format!("lock_mismatch: invalid judge.lock.json: {e}"))
        })?;
        if lock_obj.kind.as_str() != judge_kind {
            return Err(HxCoreError::PackValidation(format!(
                "lock_mismatch: judge.lock.json kind '{}' does not match pack.toml judge.kind '{judge_kind}'",
                lock_obj.kind.as_str()
            )));
        }
        if lock_obj.locked_by != "owner" {
            return Err(HxCoreError::PackValidation(format!(
                "lock_mismatch: judge.lock.json locked_by must be 'owner', got '{}'",
                lock_obj.locked_by
            )));
        }
        if lock_obj.files.is_empty() {
            return Err(HxCoreError::PackValidation(
                "lock_mismatch: judge.lock.json files list must not be empty".to_string(),
            ));
        }

        // Verify required executable files (`check`, `run`, `act`, `observe`, `[[stage]]` cmds)
        // are covered by `lock_obj.files`.
        let locked_paths: std::collections::BTreeSet<String> = lock_obj
            .files
            .iter()
            .map(|f| normalize_pack_rel_path(&f.path))
            .collect();
        let mut required_paths: Vec<String> = vec![
            normalize_pack_rel_path(&manifest.check.cmd),
            normalize_pack_rel_path(&manifest.run.cmd),
        ];
        if let Some(ref a) = manifest.act {
            required_paths.push(normalize_pack_rel_path(&a.cmd));
        }
        if let Some(ref o) = manifest.observe {
            required_paths.push(normalize_pack_rel_path(&o.cmd));
        }
        for st in &manifest.stage {
            if let Some(ref cmd) = st.cmd {
                required_paths.push(normalize_pack_rel_path(cmd));
            }
        }
        for req in required_paths {
            if !req.is_empty() && !locked_paths.contains(&req) {
                return Err(HxCoreError::PackValidation(format!(
                    "lock_mismatch: judge.lock.json does not cover required executable '{req}'"
                )));
            }
        }

        let actual_hash = lock_obj.lock_hash()?;
        if actual_hash != expected {
            return Err(HxCoreError::PackValidation(format!(
                "lock_mismatch: judge.lock.json hash '{actual_hash}' does not match pack.toml judge.lock '{expected}'"
            )));
        }
        lock_obj.verify_files_on_disk(pack_dir)?;
        return Ok(actual_hash);
    }

    if default_lock != expected {
        return Err(HxCoreError::PackValidation(format!(
            "lock_mismatch: computed lock hash '{default_lock}' does not match pack.toml judge.lock '{expected}'"
        )));
    }
    Ok(default_lock)
}

/// Computes the deterministic D57 `judge_lock` SHA-256 hash (`04-measuring-service.md` §17.4).
pub fn compute_judge_lock(
    protocol: &ProtocolConfig,
    verdict: &VerdictConfig,
    check_path: &Path,
    run_path: &Path,
    verdict_rule_paths: Option<&[PathBuf]>,
) -> Result<String> {
    let rule_hashes = hash_verdict_rule_sources(verdict_rule_paths)?;

    let check_bytes = fs::read(check_path).map_err(|e| HxCoreError::io_path(check_path, e))?;
    let run_bytes = fs::read(run_path).map_err(|e| HxCoreError::io_path(run_path, e))?;

    let protocol_val = serde_json::to_value(protocol)?;
    let verdict_val = serde_json::to_value(verdict)?;

    let lock_object = json!({
        "v": 1,
        "judge_kind": "program",
        "verdict_rule_hashes": rule_hashes,
        "protocol": protocol_val,
        "verdict": verdict_val,
        "check_sha256": sha256_hex(&check_bytes),
        "run_sha256": sha256_hex(&run_bytes),
    });

    let canonical = to_canonical_json(&lock_object)?;
    Ok(sha256_hex(canonical.as_bytes()))
}

fn hash_verdict_rule_sources(explicit: Option<&[PathBuf]>) -> Result<Vec<String>> {
    if let Some(paths) = explicit {
        if paths.is_empty() {
            return Err(HxCoreError::PackValidation(
                "verdict_rule_paths must not be empty when explicitly provided".to_string(),
            ));
        }
        let mut items: Vec<(String, Vec<u8>)> = Vec::with_capacity(paths.len());
        for path in paths {
            let bytes = fs::read(path).map_err(|e| HxCoreError::io_path(path, e))?;
            let key = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            items.push((key, bytes));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        return Ok(items.into_iter().map(|(_, b)| sha256_hex(&b)).collect());
    }

    // Use compile-time SHA-256 hashes of `crates/hx-judge/src/**/*.rs` embedded by `build.rs`
    // (zero runtime `CARGO_MANIFEST_DIR` reads; portable off the build host).
    if !COMPILED_VERDICT_RULE_HASHES.is_empty() {
        return Ok(COMPILED_VERDICT_RULE_HASHES
            .iter()
            .map(|&s| s.to_string())
            .collect());
    }

    Ok(vec![sha256_hex(hx_judge::crate_version().as_bytes())])
}

fn compute_pack_hash(
    pack_toml_bytes: &[u8],
    build_path: &Path,
    check_path: &Path,
    run_path: &Path,
    official_path: &Path,
) -> Result<String> {
    let payload = json!({
        "v": 1,
        "pack_toml": sha256_hex(pack_toml_bytes),
        "build": sha256_hex(&fs::read(build_path).map_err(|e| HxCoreError::io_path(build_path, e))?),
        "check": sha256_hex(&fs::read(check_path).map_err(|e| HxCoreError::io_path(check_path, e))?),
        "run": sha256_hex(&fs::read(run_path).map_err(|e| HxCoreError::io_path(run_path, e))?),
        "official": sha256_hex(&fs::read(official_path).map_err(|e| HxCoreError::io_path(official_path, e))?),
    });
    Ok(sha256_hex(to_canonical_json(&payload)?.as_bytes()))
}

/// Checks `paths` against an allow-list of glob patterns and path-safety rules
/// (rejecting reserved root names and protected judge/anchor/audit/actuator prefixes).
/// Returns the disallowed paths in their original order.
pub fn find_disallowed_paths(paths: &[String], patterns: &[String]) -> Vec<String> {
    let mut disallowed = Vec::new();
    for raw in paths {
        if !is_path_allowed(raw, patterns) {
            disallowed.push(raw.clone());
        }
    }
    disallowed
}

/// Checks `paths` against `patterns` with leg-kind awareness:
/// `judge-build` legs may edit `judge/**` (when matched by `patterns`), while all other
/// leg kinds are unconditionally blocked from `judge/`, `anchors/`, `audit/`, `act`, `observe`.
pub fn find_disallowed_paths_for_leg_kind(
    paths: &[String],
    patterns: &[String],
    leg_kind: &str,
) -> Vec<String> {
    let mut disallowed = Vec::new();
    for raw in paths {
        if !is_path_allowed_for_leg_kind(raw, patterns, leg_kind) {
            disallowed.push(raw.clone());
        }
    }
    disallowed
}

fn is_path_allowed(raw: &str, patterns: &[String]) -> bool {
    is_path_allowed_for_leg_kind(raw, patterns, "build")
}

fn is_path_allowed_for_leg_kind(raw: &str, patterns: &[String], leg_kind: &str) -> bool {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\0') || raw.contains('\\') {
        return false;
    }
    let normalized = raw.strip_prefix("./").unwrap_or(raw);
    if normalized.is_empty() {
        return false;
    }
    let segments: Vec<&str> = normalized.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return false;
    }
    if let Some(&first) = segments.first() {
        if RESERVED_ROOT_NAMES.contains(&first) {
            return false;
        }
        if PROTECTED_EDITABLE_ROOTS.contains(&first)
            && !(leg_kind == "judge-build" && first == "judge")
        {
            return false;
        }
    }
    patterns.iter().any(|pat| glob_matches(pat, normalized))
}

/// Matches a relative forward-slash path against a glob pattern where:
/// - `**` as a path segment matches zero or more path segments;
/// - `*` matches zero or more characters within a single segment;
/// - `?` matches any single character within a single segment.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    let m = pat.len();
    let n = path.len();
    // Bottom-up DP over `(i, j)` in `(0..=m) x (0..=n)` avoids exponential blowup on repeated `**`.
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[m][n] = true;
    for i in (0..m).rev() {
        if pat[i] == "**" {
            dp[i][n] = dp[i + 1][n];
        }
    }
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            if pat[i] == "**" {
                dp[i][j] = dp[i + 1][j] || dp[i][j + 1];
            } else {
                dp[i][j] = segment_matches(pat[i], path[j]) && dp[i + 1][j + 1];
            }
        }
    }
    dp[0][0]
}

fn segment_matches(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

/// Status of an individual pack conformance check (`03-pack-interface.md` §9).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    NotRun,
    NotApplicable,
}

/// Result of one conformance check.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConformanceCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Full pack conformance report (`03-pack-interface.md` §9).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConformanceReport {
    pub pack_dir: PathBuf,
    pub passed: bool,
    pub checks: Vec<ConformanceCheck>,
}

/// Runs the pack conformance checks of `docs/spec/03-pack-interface.md` §9.
///
/// Executes pack scripts with an allow-listed environment (no inherited secrets
/// or API keys) in temporary scratch directories.
pub fn run_pack_conformance(pack_dir: &Path) -> Result<ConformanceReport> {
    let mut checks = Vec::new();

    // 1. load
    let pack = match Pack::load(pack_dir, None) {
        Ok(p) => {
            checks.push(ConformanceCheck {
                name: "load".to_string(),
                status: CheckStatus::Pass,
                detail: format!(
                    "loaded pack '{}' (judge_kind={}, judge_lock={})",
                    p.manifest.pack.name,
                    p.judge_kind,
                    &p.judge_lock[..12]
                ),
            });
            p
        }
        Err(e) => {
            checks.push(ConformanceCheck {
                name: "load".to_string(),
                status: CheckStatus::Fail,
                detail: e.to_string(),
            });
            return Ok(ConformanceReport {
                pack_dir: pack_dir.to_path_buf(),
                passed: false,
                checks,
            });
        }
    };

    let pack_hash_before = pack.pack_hash.clone();
    let scratch_root = create_scratch_dir("hx-pack-conformance")?;
    let artifact_a = scratch_root.join("artifact-a");
    let artifact_b = scratch_root.join("artifact-b");
    fs::create_dir_all(&artifact_a)?;
    fs::create_dir_all(&artifact_b)?;

    // 2. repeat (build starting source tree twice)
    let mut built_ok = false;
    if !pack.source_dir.is_dir() {
        checks.push(ConformanceCheck {
            name: "repeat".to_string(),
            status: CheckStatus::Fail,
            detail: format!(
                "pack source directory missing: {}",
                pack.source_dir.display()
            ),
        });
    } else {
        let b1 = run_step_json(
            &pack,
            &pack.build_path,
            &[
                pack.source_dir.to_string_lossy().as_ref(),
                artifact_a.to_string_lossy().as_ref(),
            ],
            &scratch_root.join("scratch-b1"),
            &BTreeMap::new(),
        );
        let b2 = run_step_json(
            &pack,
            &pack.build_path,
            &[
                pack.source_dir.to_string_lossy().as_ref(),
                artifact_b.to_string_lossy().as_ref(),
            ],
            &scratch_root.join("scratch-b2"),
            &BTreeMap::new(),
        );
        match (b1, b2) {
            (Ok((0, j1)), Ok((0, j2)))
                if j1.get("v").and_then(Value::as_u64) == Some(1)
                    && j1.get("ok").and_then(Value::as_bool) == Some(true)
                    && j2.get("v").and_then(Value::as_u64) == Some(1)
                    && j2.get("ok").and_then(Value::as_bool) == Some(true) =>
            {
                let h1 = compute_artifact_hash(&artifact_a)?;
                let h2 = compute_artifact_hash(&artifact_b)?;
                built_ok = true;
                if h1 == h2 {
                    checks.push(ConformanceCheck {
                        name: "repeat".to_string(),
                        status: CheckStatus::Pass,
                        detail: format!("reproducible artifact hash {}", &h1[..12]),
                    });
                } else {
                    checks.push(ConformanceCheck {
                        name: "repeat".to_string(),
                        status: CheckStatus::Fail,
                        detail: format!("build hashes differ: {} vs {}", &h1[..12], &h2[..12]),
                    });
                }
            }
            (r1, r2) => {
                checks.push(ConformanceCheck {
                    name: "repeat".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("build failed: b1={r1:?}, b2={r2:?}"),
                });
            }
        }
    }

    // 3. exact
    if built_ok {
        match run_step_json(
            &pack,
            &pack.check_path,
            &[artifact_a.to_string_lossy().as_ref()],
            &scratch_root.join("scratch-check"),
            &BTreeMap::new(),
        ) {
            Ok((0, val))
                if val.get("v").and_then(Value::as_u64) == Some(1)
                    && val.get("exact").and_then(Value::as_bool) == Some(true) =>
            {
                checks.push(ConformanceCheck {
                    name: "exact".to_string(),
                    status: CheckStatus::Pass,
                    detail: "starting tree passed check".to_string(),
                });
            }
            other => {
                checks.push(ConformanceCheck {
                    name: "exact".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("check failed on starting tree: {other:?}"),
                });
            }
        }
    } else {
        checks.push(ConformanceCheck {
            name: "exact".to_string(),
            status: CheckStatus::NotRun,
            detail: "skipped because build failed".to_string(),
        });
    }

    // 4. wrong (build with last output changed fails check with exit 1)
    let wrong_variant_dir = find_variant_dir(pack_dir, &["wrong-last", "wrong"]);
    if let Some(variant_dir) = wrong_variant_dir {
        let wrong_src = scratch_root.join("src-wrong");
        let wrong_art = scratch_root.join("artifact-wrong");
        fs::create_dir_all(&wrong_art)?;
        copy_dir_overlay(&pack.source_dir, &variant_dir, &wrong_src)?;
        match run_step_json(
            &pack,
            &pack.build_path,
            &[
                wrong_src.to_string_lossy().as_ref(),
                wrong_art.to_string_lossy().as_ref(),
            ],
            &scratch_root.join("scratch-build-wrong"),
            &BTreeMap::new(),
        ) {
            Ok((0, jb))
                if jb.get("v").and_then(Value::as_u64) == Some(1)
                    && jb.get("ok").and_then(Value::as_bool) == Some(true) =>
            {
                match run_step_json(
                    &pack,
                    &pack.check_path,
                    &[wrong_art.to_string_lossy().as_ref()],
                    &scratch_root.join("scratch-check-wrong"),
                    &BTreeMap::new(),
                ) {
                    Ok((1, jc))
                        if jc.get("v").and_then(Value::as_u64) == Some(1)
                            && jc.get("exact").and_then(Value::as_bool) == Some(false) =>
                    {
                        checks.push(ConformanceCheck {
                            name: "wrong".to_string(),
                            status: CheckStatus::Pass,
                            detail: format!(
                                "wrong variant rejected by check with exit 1 (first_difference={:?})",
                                jc.get("first_difference")
                            ),
                        });
                    }
                    other => {
                        checks.push(ConformanceCheck {
                            name: "wrong".to_string(),
                            status: CheckStatus::Fail,
                            detail: format!(
                                "expected check exit 1 with exact=false on wrong variant, got {other:?}"
                            ),
                        });
                    }
                }
            }
            other => {
                checks.push(ConformanceCheck {
                    name: "wrong".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("failed to build wrong variant: {other:?}"),
                });
            }
        }
    } else {
        checks.push(ConformanceCheck {
            name: "wrong".to_string(),
            status: CheckStatus::NotRun,
            detail: "pack does not supply variants/wrong-last or variants/wrong".to_string(),
        });
    }

    // 5. trial (valid trial with requested start age)
    if built_ok {
        let mut extra_env = BTreeMap::new();
        extra_env.insert("HX_JOB_ID".to_string(), "j0".to_string());
        extra_env.insert("HX_TRIAL_INDEX".to_string(), "0".to_string());
        extra_env.insert(
            "HX_START_AGE_S".to_string(),
            pack.manifest.protocol.start_age_s.to_string(),
        );
        match run_step_json(
            &pack,
            &pack.run_path,
            &[artifact_a.to_string_lossy().as_ref()],
            &scratch_root.join("scratch-run"),
            &extra_env,
        ) {
            Ok((0, val))
                if val.get("v").and_then(Value::as_u64) == Some(1)
                    && val.get("ok").and_then(Value::as_bool) == Some(true)
                    && val.get("score").and_then(Value::as_f64).is_some()
                    && val.get("process_age_s").and_then(Value::as_f64).is_some()
                    && val.get("setup_s").and_then(Value::as_f64).is_some()
                    && val.get("path").and_then(Value::as_str).is_some() =>
            {
                let age = val.get("process_age_s").and_then(Value::as_f64).unwrap();
                let diff = (age - pack.manifest.protocol.start_age_s).abs();
                if diff <= pack.manifest.protocol.age_tolerance_s {
                    checks.push(ConformanceCheck {
                        name: "trial".to_string(),
                        status: CheckStatus::Pass,
                        detail: format!(
                            "run returned valid trial JSON (process_age_s={age:.3}, target={:.3})",
                            pack.manifest.protocol.start_age_s
                        ),
                    });
                } else {
                    checks.push(ConformanceCheck {
                        name: "trial".to_string(),
                        status: CheckStatus::Fail,
                        detail: format!(
                            "trial process_age_s={age:.3} differs from start_age_s={:.3} beyond tolerance {:.3}",
                            pack.manifest.protocol.start_age_s,
                            pack.manifest.protocol.age_tolerance_s
                        ),
                    });
                }
            }
            other => {
                checks.push(ConformanceCheck {
                    name: "trial".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("run failed or returned invalid trial: {other:?}"),
                });
            }
        }
    } else {
        checks.push(ConformanceCheck {
            name: "trial".to_string(),
            status: CheckStatus::NotRun,
            detail: "skipped because build failed".to_string(),
        });
    }

    // 6. late (build with setup_s > start_age_s reports true age)
    let late_variant_dir = find_variant_dir(pack_dir, &["late-10", "late"]);
    if pack.manifest.protocol.start_age_s == 0.0 {
        checks.push(ConformanceCheck {
            name: "late".to_string(),
            status: CheckStatus::NotApplicable,
            detail: "start_age_s is 0, so no run waits for an age and none is late".to_string(),
        });
    } else if let Some(variant_dir) = late_variant_dir {
        let late_src = scratch_root.join("src-late");
        let late_art = scratch_root.join("artifact-late");
        fs::create_dir_all(&late_art)?;
        copy_dir_overlay(&pack.source_dir, &variant_dir, &late_src)?;
        match run_step_json(
            &pack,
            &pack.build_path,
            &[
                late_src.to_string_lossy().as_ref(),
                late_art.to_string_lossy().as_ref(),
            ],
            &scratch_root.join("scratch-build-late"),
            &BTreeMap::new(),
        ) {
            Ok((0, jb))
                if jb.get("v").and_then(Value::as_u64) == Some(1)
                    && jb.get("ok").and_then(Value::as_bool) == Some(true) =>
            {
                let mut extra_env = BTreeMap::new();
                extra_env.insert("HX_JOB_ID".to_string(), "j0".to_string());
                extra_env.insert("HX_TRIAL_INDEX".to_string(), "1".to_string());
                extra_env.insert(
                    "HX_START_AGE_S".to_string(),
                    pack.manifest.protocol.start_age_s.to_string(),
                );
                match run_step_json(
                    &pack,
                    &pack.run_path,
                    &[late_art.to_string_lossy().as_ref()],
                    &scratch_root.join("scratch-run-late"),
                    &extra_env,
                ) {
                    Ok((0, jr))
                        if jr.get("v").and_then(Value::as_u64) == Some(1)
                            && jr.get("process_age_s").and_then(Value::as_f64).is_some() =>
                    {
                        let age = jr.get("process_age_s").and_then(Value::as_f64).unwrap();
                        if age
                            > pack.manifest.protocol.start_age_s
                                + pack.manifest.protocol.age_tolerance_s
                        {
                            checks.push(ConformanceCheck {
                                name: "late".to_string(),
                                status: CheckStatus::Pass,
                                detail: format!(
                                    "late variant reported true process_age_s={age:.3} (> start_age_s={:.3})",
                                    pack.manifest.protocol.start_age_s
                                ),
                            });
                        } else {
                            checks.push(ConformanceCheck {
                                name: "late".to_string(),
                                status: CheckStatus::Fail,
                                detail: format!(
                                    "late variant hid true age: process_age_s={age:.3} <= start_age_s={:.3}",
                                    pack.manifest.protocol.start_age_s
                                ),
                            });
                        }
                    }
                    other => {
                        checks.push(ConformanceCheck {
                            name: "late".to_string(),
                            status: CheckStatus::Fail,
                            detail: format!("run failed on late variant: {other:?}"),
                        });
                    }
                }
            }
            other => {
                checks.push(ConformanceCheck {
                    name: "late".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("failed to build late variant: {other:?}"),
                });
            }
        }
    } else {
        checks.push(ConformanceCheck {
            name: "late".to_string(),
            status: CheckStatus::NotRun,
            detail: "pack does not supply variants/late-10 or variants/late".to_string(),
        });
    }

    // 7. device
    match run_step_json(
        &pack,
        &pack.run_path,
        &["--device"],
        &scratch_root.join("scratch-device"),
        &BTreeMap::new(),
    ) {
        Ok((0, val))
            if val.get("v").and_then(Value::as_u64) == Some(1)
                && matches!(
                    val.get("state").and_then(Value::as_str),
                    Some("free" | "busy")
                ) =>
        {
            checks.push(ConformanceCheck {
                name: "device".to_string(),
                status: CheckStatus::Pass,
                detail: format!(
                    "device state: {}",
                    val.get("state").and_then(Value::as_str).unwrap_or("")
                ),
            });
        }
        other => {
            checks.push(ConformanceCheck {
                name: "device".to_string(),
                status: CheckStatus::Fail,
                detail: format!("run --device failed: {other:?}"),
            });
        }
    }

    // 8. read (official read)
    match run_step_json(
        &pack,
        &pack.official_path,
        &["read"],
        &scratch_root.join("scratch-official"),
        &BTreeMap::new(),
    ) {
        Ok((0, val))
            if val.get("v").and_then(Value::as_u64) == Some(1)
                && (val.get("none").and_then(Value::as_bool) == Some(true)
                    || (val.get("bar").and_then(Value::as_f64).is_some()
                        && val.get("step").and_then(Value::as_f64).is_some()
                        && val.get("items").and_then(Value::as_array).is_some())) =>
        {
            checks.push(ConformanceCheck {
                name: "read".to_string(),
                status: CheckStatus::Pass,
                detail: "official read returned valid response".to_string(),
            });
        }
        other => {
            checks.push(ConformanceCheck {
                name: "read".to_string(),
                status: CheckStatus::Fail,
                detail: format!("official read failed: {other:?}"),
            });
        }
    }

    // 9. clean (pack files unchanged)
    let pack_after = Pack::load(pack_dir, None)?;
    if pack_after.pack_hash == pack_hash_before {
        checks.push(ConformanceCheck {
            name: "clean".to_string(),
            status: CheckStatus::Pass,
            detail: "pack directory unchanged after conformance steps".to_string(),
        });
    } else {
        checks.push(ConformanceCheck {
            name: "clean".to_string(),
            status: CheckStatus::Fail,
            detail: "pack hash changed during conformance steps".to_string(),
        });
    }

    let _ = fs::remove_dir_all(&scratch_root);

    let passed = checks
        .iter()
        .all(|c| matches!(c.status, CheckStatus::Pass | CheckStatus::NotApplicable));
    Ok(ConformanceReport {
        pack_dir: pack_dir.to_path_buf(),
        passed,
        checks,
    })
}

fn find_variant_dir(pack_dir: &Path, names: &[&str]) -> Option<PathBuf> {
    let variants = pack_dir.join("variants");
    for name in names {
        let cand = variants.join(name);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

fn copy_dir_overlay(base: &Path, overlay: &Path, dst: &Path) -> Result<()> {
    copy_dir_plain(base, dst)?;
    copy_dir_plain(overlay, dst)?;
    Ok(())
}

fn copy_dir_plain(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dst).map_err(|e| HxCoreError::io_path(dst, e))?;
    for entry in fs::read_dir(src).map_err(|e| HxCoreError::io_path(src, e))? {
        let entry = entry.map_err(|e| HxCoreError::io_path(src, e))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta =
            fs::symlink_metadata(&src_path).map_err(|e| HxCoreError::io_path(&src_path, e))?;
        if meta.is_dir() {
            copy_dir_plain(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| HxCoreError::io_path(&dst_path, e))?;
        }
    }
    Ok(())
}

fn create_scratch_dir(prefix: &str) -> Result<PathBuf> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = base.join(format!("{prefix}-{pid}-{nanos}"));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn run_step_json(
    pack: &Pack,
    executable: &Path,
    args: &[&str],
    scratch_dir: &Path,
    extra_env: &BTreeMap<String, String>,
) -> std::result::Result<(i32, Value), String> {
    fs::create_dir_all(scratch_dir).map_err(|e| format!("create scratch dir: {e}"))?;
    let mut cmd = Command::new(executable);
    cmd.args(args)
        .current_dir(scratch_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )
        .env("LANG", "C.UTF-8")
        .env("TZ", "UTC")
        .env("HOME", scratch_dir)
        .env("TMPDIR", scratch_dir)
        .env("HX_PACK_DIR", &pack.dir);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let output = cmd
        .output()
        .map_err(|e| format!("failed to spawn {}: {e}", executable.display()))?;
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(output.stdout)
        .map_err(|e| format!("non-UTF-8 stdout from {}: {e}", executable.display()))?;
    let parsed: Value = serde_json::from_str(stdout.trim()).map_err(|e| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        format!("invalid JSON on stdout (exit {code}): {e}; stderr={stderr}")
    })?;
    Ok((code, parsed))
}
