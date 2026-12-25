//! Fail-closed export filter, canary/private-text scanner, template-only public
//! notes generator, lifted-piece credit enforcement, changed-line rules-reading
//! verification, and M0-T05 ceiling/exactness gate
//! (`docs/spec/08-privacy-and-release.md` §5, `docs/spec/03-pack-interface.md` §7,
//! `fixtures/README.md` §6, M3-01, M3-T03).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::{
    compute_artifact_hash, find_disallowed_paths, glob_matches, sha256_hex, to_canonical_json,
    CanarySpec, Ledger, Pack, RESERVED_ROOT_NAMES,
};

use crate::error::{ReleaseError, Result};

/// Paths that are NEVER exported regardless of what `export.allow` says
/// (`docs/spec/08-privacy-and-release.md` §5).
const NEVER_EXPORTED_PREFIXES: &[&str] = &[
    ".git",
    "ledger",
    "streams",
    "audit",
    "anchors",
    "debrief",
    "held",
    "outbox",
    "inbox",
    "brief.md",
    "result.json",
    "ask",
];

/// File extensions / filenames that are never exported even if matched by a broad glob.
const NEVER_EXPORTED_NAMES: &[&str] = &[
    "events.jsonl",
    "view.sqlite",
    "brief.md",
    "result.json",
    "ask",
    "STOP",
];

/// Piece included in a release tree that has a fallback path (Spec 08 §5 step 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackPieceCheck {
    pub piece_id: String,
    pub switch_name: String,
    pub forced_on_passed: bool,
}

/// Lifted public piece included in the release tree (must be credited in public notes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiftedPiece {
    pub piece_id: String,
    pub description: String,
}

/// Explicit credit for a lifted piece (`docs/spec/08-privacy-and-release.md` §5 step 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditEntry {
    pub piece_id: String,
    pub public_item_id: String,
    pub attribution: String,
}

/// 1-indexed inclusive line range read against the contest rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRange {
    pub start: usize,
    pub end: usize,
}

impl LineRange {
    pub fn contains(self, line: usize) -> bool {
        self.start <= line && line <= self.end
    }
}

/// Recorded reading of every changed line against the contest rules (Spec 08 §5 step 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesReadingRecord {
    /// Who performed the reading (e.g. `"owner"` or `"leg:l12"`).
    pub reader: String,
    /// SHA-256 hex digest of the complete diff text that was read.
    pub diff_hash: String,
    /// Map from relative file path to inclusive 1-indexed line ranges read in the new file.
    pub ranges_by_file: BTreeMap<String, Vec<LineRange>>,
}

/// Deployment-specific sensitive strings that must never appear in an export (Spec 08 §5.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentScanConfig {
    pub evaluator_ids: Vec<String>,
    pub host_names: Vec<String>,
    pub zone_paths: Vec<String>,
    pub extra_forbidden: Vec<String>,
}

/// Complete request to run the 6-step fail-closed export filter (Spec 08 §5).
#[derive(Debug, Clone)]
pub struct ExportRequest {
    /// Commit hash of the release candidate.
    pub commit_hash: String,
    /// Artifact hash of the checked release candidate (if pre-built in ledger).
    pub artifact_hash: Option<String>,
    /// Additional commit hashes included in the tree (checked for `never_exact`).
    pub included_commits: Vec<String>,
    /// Additional artifact hashes included in the tree (checked for `never_exact`).
    pub included_artifacts: Vec<String>,
    /// Whether the release candidate passed exactness check (also cross-checked with ledger).
    pub exact_verified: bool,
    /// Pieces in this release that have a fallback path (all must have passed forced-on check).
    pub fallback_checks: Vec<FallbackPieceCheck>,
    /// Source tree directory to export from (allow-listed files are copied from here).
    pub source_tree: PathBuf,
    /// Public parent tree directory (used to compute the owner diff and changed lines).
    pub parent_tree: PathBuf,
    /// Public parent tree hash (recorded in the export report).
    pub parent_tree_hash: String,
    /// Root directory where the fresh staging export tree will be created on success.
    pub staging_root: PathBuf,
    /// Optional explicit override for `export.allow` (defaults to `pack.manifest.export.allow`).
    /// Passing `Some(vec![])` tests fail-closed on a missing/empty allow-list.
    pub allow_override: Option<Vec<String>>,
    /// Optional explicit override for `notes_template` path (defaults to `pack.manifest.export.notes_template`).
    pub notes_template_override: Option<Option<PathBuf>>,
    /// Allowed public summary text substituted into `{{mechanism}}`.
    pub mechanism_summary: String,
    /// Lifted pieces included in this release (every one must have a matching credit).
    pub lifted_pieces: Vec<LiftedPiece>,
    /// Credits for lifted pieces.
    pub credits: Vec<CreditEntry>,
    /// Optional unallowed extra notes text (if `Some`, step 3 refuses immediately!).
    pub extra_notes_text: Option<String>,
    /// Canaries to scan for (exact, case-folded, underscore/hyphen, line-break split).
    pub canaries: Vec<CanarySpec>,
    /// Deployment-specific forbidden strings (evaluators, hosts, zone paths, etc.).
    pub deployment: DeploymentScanConfig,
    /// Recorded changed-line reading against contest rules (required; missing/incomplete refuses).
    pub rules_reading: Option<RulesReadingRecord>,
    /// Ledger record IDs that become `open` once this tree is published (Spec 08 §10).
    pub becomes_open: Vec<String>,
}

/// One exported file entry in [`ExportReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedFileEntry {
    pub path: String,
    pub sha256: String,
}

/// One scan hit recorded when step 4 refuses an export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanMatch {
    pub category: String,
    pub target: String,
    pub indicator: String,
}

/// Scan summary stored in [`ExportReport`] (Spec 08 §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanSummary {
    pub canaries_searched: usize,
    pub claims_searched: usize,
    pub prices_searched: usize,
    pub record_ids_searched: usize,
    pub deployment_patterns_searched: usize,
    pub matches: usize,
}

/// Complete export report stored as a ledger blob (Spec 08 §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    pub tree: String,
    pub parent: String,
    pub files: Vec<ExportedFileEntry>,
    /// Number of paths in `source_tree` held back by `export.allow` (count only, never private paths).
    pub left_out: usize,
    /// SHA-256 blob hash of the generated public notes.
    pub notes: String,
    /// SHA-256 blob hash of the complete owner diff against `parent`.
    pub diff_hash: String,
    pub credits: Vec<CreditEntry>,
    pub scan: ScanSummary,
    pub rules_reading: RulesReadingRecord,
    pub becomes_open: Vec<String>,
}

/// Successful output of [`export_release_tree`].
#[derive(Debug, Clone)]
pub struct StagedExport {
    pub tree_hash: String,
    pub staged_tree_dir: PathBuf,
    pub notes_path: PathBuf,
    pub notes_text: String,
    pub diff_text: String,
    pub report: ExportReport,
    pub report_blob_hash: String,
}

/// Computed diff and changed 1-indexed line numbers per file between two trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDiff {
    pub diff_text: String,
    pub diff_hash: String,
    /// For each file with added or modified lines in the new tree, the sorted 1-indexed line numbers.
    pub changed_lines_by_file: BTreeMap<String, Vec<usize>>,
    /// Files present in parent that were deleted in the export tree.
    pub deleted_files: Vec<String>,
}

/// Computes a deterministic unified-style line diff between `parent_tree` and `export_tree`,
/// along with the exact 1-indexed changed line numbers per file in `export_tree`.
pub fn compute_tree_diff(parent_tree: &Path, export_tree: &Path) -> Result<TreeDiff> {
    let parent_files = collect_regular_files_map(parent_tree)?;
    let export_files = collect_regular_files_map(export_tree)?;

    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    all_paths.extend(parent_files.keys().cloned());
    all_paths.extend(export_files.keys().cloned());

    let mut diff_text = String::new();
    let mut changed_lines_by_file: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut deleted_files: Vec<String> = Vec::new();

    for rel in all_paths {
        match (parent_files.get(&rel), export_files.get(&rel)) {
            (Some(old_bytes), Some(new_bytes)) if old_bytes == new_bytes => {}
            (None, Some(new_bytes)) => {
                let new_str = String::from_utf8_lossy(new_bytes);
                let new_lines: Vec<&str> = split_lines_preserve(&new_str);
                diff_text.push_str(&format!("--- /dev/null\n+++ b/{rel}\n"));
                let mut changed = Vec::new();
                for (idx, line) in new_lines.iter().enumerate() {
                    let lineno = idx + 1;
                    diff_text.push_str(&format!("+{lineno}: {line}\n"));
                    changed.push(lineno);
                }
                if changed.is_empty() {
                    // Empty newly added file still counts as line 1 so reader must inspect it.
                    changed.push(1);
                }
                changed_lines_by_file.insert(rel, changed);
            }
            (Some(old_bytes), None) => {
                let old_str = String::from_utf8_lossy(old_bytes);
                let old_lines: Vec<&str> = split_lines_preserve(&old_str);
                diff_text.push_str(&format!("--- a/{rel}\n+++ /dev/null\n"));
                for (idx, line) in old_lines.iter().enumerate() {
                    diff_text.push_str(&format!("-{}: {line}\n", idx + 1));
                }
                deleted_files.push(rel.clone());
                // Record line 1 as requiring review for deletion.
                changed_lines_by_file.insert(rel, vec![1]);
            }
            (Some(old_bytes), Some(new_bytes)) => {
                let old_str = String::from_utf8_lossy(old_bytes);
                let new_str = String::from_utf8_lossy(new_bytes);
                let old_lines = split_lines_preserve(&old_str);
                let new_lines = split_lines_preserve(&new_str);

                diff_text.push_str(&format!("--- a/{rel}\n+++ b/{rel}\n"));
                let changed = diff_line_sequences(&old_lines, &new_lines, &mut diff_text);
                if !changed.is_empty() {
                    changed_lines_by_file.insert(rel, changed);
                }
            }
            (None, None) => {}
        }
    }

    let diff_hash = sha256_hex(diff_text.as_bytes());
    Ok(TreeDiff {
        diff_text,
        diff_hash,
        changed_lines_by_file,
        deleted_files,
    })
}

/// Convenience helper for callers/tests to build a complete [`RulesReadingRecord`] covering
/// every changed line in `diff`.
pub fn full_coverage_rules_reading(reader: &str, diff: &TreeDiff) -> RulesReadingRecord {
    let mut ranges_by_file = BTreeMap::new();
    for (file, lines) in &diff.changed_lines_by_file {
        if let (Some(&first), Some(&last)) = (lines.first(), lines.last()) {
            ranges_by_file.insert(
                file.clone(),
                vec![LineRange {
                    start: first,
                    end: last,
                }],
            );
        }
    }
    RulesReadingRecord {
        reader: reader.to_string(),
        diff_hash: diff.diff_hash.clone(),
        ranges_by_file,
    }
}

/// Runs the full 6-step fail-closed export filter (`docs/spec/08-privacy-and-release.md` §5).
///
/// On ANY error, refusal, or match, the temporary staging directory is deleted and
/// **nothing** is exported to `req.staging_root`.
pub fn export_release_tree(
    ledger: &mut Ledger,
    pack: &Pack,
    req: &ExportRequest,
) -> Result<StagedExport> {
    fs::create_dir_all(&req.staging_root)?;
    let tmp_dir = make_temp_staging_dir(&req.staging_root)?;
    let tmp_tree = tmp_dir.join("tree");
    fs::create_dir_all(&tmp_tree)?;

    let outcome = run_export_steps(ledger, pack, req, &tmp_tree, &tmp_dir);
    match outcome {
        Ok(staged) => Ok(staged),
        Err(err) => {
            // Fail closed: remove every temporary file so nothing is exported.
            let _ = fs::remove_dir_all(&tmp_dir);
            // Spec 09 §6.1: alert channels must never receive raw secret indicators,
            // deployment host names, zone paths, or private file paths.
            let (step, reason) = match &err {
                ReleaseError::ExportRefused { step, reason, .. } => {
                    (step.as_str(), reason.as_str())
                }
                _ => ("export", "internal_error"),
            };
            let _ = ledger.append(
                "alert.sent",
                "release",
                json!({
                    "code": "export_refused",
                    "commit": req.commit_hash,
                    "step": step,
                    "reason": reason,
                    "detail": format!("export refused at step '{step}' ({reason})"),
                }),
            );
            Err(err)
        }
    }
}

fn run_export_steps(
    ledger: &mut Ledger,
    pack: &Pack,
    req: &ExportRequest,
    tmp_tree: &Path,
    tmp_dir: &Path,
) -> Result<StagedExport> {
    // ------------------------------------------------------------------
    // Step 1: Tree (allow-list, fail closed)
    // ------------------------------------------------------------------
    let allow_patterns: &[String] = match &req.allow_override {
        Some(list) => list.as_slice(),
        None => pack.manifest.export.allow.as_slice(),
    };
    if allow_patterns.is_empty() {
        return Err(ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "empty_allow_list".to_string(),
            detail: "export.allow is missing or empty".to_string(),
        });
    }
    for pat in allow_patterns {
        if pat.trim().is_empty()
            || pat.starts_with('/')
            || pat.contains('\\')
            || pat.split('/').any(|s| s == "..")
        {
            return Err(ReleaseError::ExportRefused {
                step: "tree".to_string(),
                reason: "invalid_allow_pattern".to_string(),
                detail: format!("invalid export.allow pattern '{pat}'"),
            });
        }
    }

    let source_meta =
        fs::symlink_metadata(&req.source_tree).map_err(|e| ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "unreadable_source".to_string(),
            detail: format!("cannot read source tree: {e}"),
        })?;
    if !source_meta.is_dir() || source_meta.file_type().is_symlink() {
        return Err(ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "invalid_source_tree".to_string(),
            detail: "source_tree must be a real directory (not a symlink)".to_string(),
        });
    }

    let mut pattern_hits = vec![0usize; allow_patterns.len()];
    let mut exported_files: Vec<(String, Vec<u8>, bool)> = Vec::new();
    let mut left_out_count: usize = 0;

    walk_source_for_export(
        &req.source_tree,
        &req.source_tree,
        allow_patterns,
        &mut pattern_hits,
        &mut exported_files,
        &mut left_out_count,
    )?;

    for (idx, hits) in pattern_hits.iter().enumerate() {
        if *hits == 0 {
            return Err(ReleaseError::ExportRefused {
                step: "tree".to_string(),
                reason: "pattern_matched_nothing".to_string(),
                detail: format!(
                    "export.allow pattern '{}' matched no files",
                    allow_patterns[idx]
                ),
            });
        }
    }

    if exported_files.is_empty() {
        return Err(ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "no_exported_files".to_string(),
            detail: "no files matched export.allow".to_string(),
        });
    }

    // Double-check every exported relative path through hx_core's allow-list validator.
    exported_files.sort_by(|a, b| a.0.cmp(&b.0));
    let rel_paths: Vec<String> = exported_files.iter().map(|(p, _, _)| p.clone()).collect();
    let disallowed = find_disallowed_paths(&rel_paths, allow_patterns);
    if !disallowed.is_empty() {
        return Err(ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "unlisted_path".to_string(),
            detail: format!("disallowed path(s) in export: {}", disallowed.join(", ")),
        });
    }

    // Write exported files into fresh temporary tree directory.
    let mut file_entries: Vec<ExportedFileEntry> = Vec::with_capacity(exported_files.len());
    for (rel, bytes, is_exec) in &exported_files {
        let dest = tmp_tree.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, bytes)?;
        #[cfg(unix)]
        if *is_exec {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = is_exec;
        file_entries.push(ExportedFileEntry {
            path: rel.clone(),
            sha256: sha256_hex(bytes),
        });
    }

    let tree_hash = compute_artifact_hash(tmp_tree).map_err(|e| ReleaseError::ExportRefused {
        step: "tree".to_string(),
        reason: "hash_error".to_string(),
        detail: e.to_string(),
    })?;

    // ------------------------------------------------------------------
    // Step 2: Marks (M0-T05 ceiling refusal, exactness, fallback forced-on)
    // ------------------------------------------------------------------
    verify_marks(ledger, req)?;

    // ------------------------------------------------------------------
    // Step 3: Notes (strict template rendering + lifted-piece credits)
    // ------------------------------------------------------------------
    let notes_text = render_public_notes(pack, req, &tree_hash)?;

    // ------------------------------------------------------------------
    // Step 4: Scan (canaries, private claims, prices, IDs, deployment)
    // ------------------------------------------------------------------
    let (scan_summary, scan_matches) =
        scan_export_contents(ledger, req, &exported_files, &notes_text)?;
    if !scan_matches.is_empty() {
        let first = &scan_matches[0];
        return Err(ReleaseError::ExportRefused {
            step: "scan".to_string(),
            reason: format!("private_leak:{}", first.category),
            detail: format!(
                "matched {} item(s); first match category='{}' target='{}' indicator='{}'",
                scan_matches.len(),
                first.category,
                first.target,
                first.indicator
            ),
        });
    }

    // ------------------------------------------------------------------
    // Step 5: Rules reading (every changed line against public parent)
    // ------------------------------------------------------------------
    let tree_diff =
        compute_tree_diff(&req.parent_tree, tmp_tree).map_err(|e| ReleaseError::ExportRefused {
            step: "rules".to_string(),
            reason: "diff_error".to_string(),
            detail: e.to_string(),
        })?;
    let rules_reading = verify_rules_reading(req.rules_reading.as_ref(), &tree_diff)?;

    // ------------------------------------------------------------------
    // Step 6: Report & atomic commit into staging directory
    // ------------------------------------------------------------------
    let notes_blob_hash =
        ledger
            .store_blob(notes_text.as_bytes())
            .map_err(|e| ReleaseError::ExportRefused {
                step: "report".to_string(),
                reason: "blob_store_failed".to_string(),
                detail: e.to_string(),
            })?;
    let diff_blob_hash = ledger
        .store_blob(tree_diff.diff_text.as_bytes())
        .map_err(|e| ReleaseError::ExportRefused {
            step: "report".to_string(),
            reason: "blob_store_failed".to_string(),
            detail: e.to_string(),
        })?;

    let report = ExportReport {
        tree: tree_hash.clone(),
        parent: req.parent_tree_hash.clone(),
        files: file_entries,
        left_out: left_out_count,
        notes: notes_blob_hash,
        diff_hash: diff_blob_hash,
        credits: req.credits.clone(),
        scan: scan_summary,
        rules_reading,
        becomes_open: req.becomes_open.clone(),
    };

    let report_val = serde_json::to_value(&report)?;
    let report_canonical = to_canonical_json(&report_val)?;
    let report_blob_hash = ledger
        .store_blob(report_canonical.as_bytes())
        .map_err(|e| ReleaseError::ExportRefused {
            step: "report".to_string(),
            reason: "report_store_failed".to_string(),
            detail: e.to_string(),
        })?;

    // Write notes file beside staged tree and move staging directory into final location.
    let tmp_notes_path = tmp_dir.join("notes.md");
    fs::write(&tmp_notes_path, notes_text.as_bytes())?;

    let final_dir = req.staging_root.join(&tree_hash);
    if final_dir.exists() {
        fs::remove_dir_all(&final_dir)?;
    }
    fs::rename(tmp_dir, &final_dir)?;

    Ok(StagedExport {
        tree_hash,
        staged_tree_dir: final_dir.join("tree"),
        notes_path: final_dir.join("notes.md"),
        notes_text,
        diff_text: tree_diff.diff_text,
        report,
        report_blob_hash,
    })
}

fn make_temp_staging_dir(root: &Path) -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!(".tmp-export-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn walk_source_for_export(
    root: &Path,
    current: &Path,
    allow_patterns: &[String],
    pattern_hits: &mut [usize],
    exported_files: &mut Vec<(String, Vec<u8>, bool)>,
    left_out_count: &mut usize,
) -> Result<()> {
    let mut entries: Vec<PathBuf> = Vec::new();
    let rd = fs::read_dir(current).map_err(|e| ReleaseError::ExportRefused {
        step: "tree".to_string(),
        reason: "unreadable_dir".to_string(),
        detail: format!("cannot read directory: {e}"),
    })?;
    for entry in rd {
        let entry = entry.map_err(|e| ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "unreadable_entry".to_string(),
            detail: format!("cannot read directory entry: {e}"),
        })?;
        entries.push(entry.path());
    }
    entries.sort();

    for path in entries {
        let meta = fs::symlink_metadata(&path).map_err(|e| ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "unclassifiable_path".to_string(),
            detail: format!("cannot stat path: {e}"),
        })?;
        let rel = path
            .strip_prefix(root)
            .map_err(|e| ReleaseError::ExportRefused {
                step: "tree".to_string(),
                reason: "path_error".to_string(),
                detail: e.to_string(),
            })?;
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");

        let ft = meta.file_type();
        if ft.is_symlink() {
            // Spec 08 §5 step 1: refuse ALL symlinks anywhere in `source_tree` (fail closed).
            return Err(ReleaseError::ExportRefused {
                step: "tree".to_string(),
                reason: "symlink_not_allowed".to_string(),
                detail: format!("symbolic link not permitted in source tree: {rel_str}"),
            });
        }
        if ft.is_dir() {
            // Top-level `.git` metadata directory is left out unless explicitly allowed.
            if rel_str == ".git"
                && !allow_patterns
                    .iter()
                    .any(|p| p == ".git" || p.starts_with(".git/"))
            {
                *left_out_count += 1;
                continue;
            }
            // Refuse forbidden directory names (`.git`, `streams`, `ledger`, `audit`, `anchors`,
            // etc.) whenever they could be reached by any allow pattern.
            if is_never_exported_path(&rel_str)
                && (allow_patterns.iter().any(|p| glob_matches(p, &rel_str))
                    || is_prefix_of_any_pattern(&rel_str, allow_patterns))
            {
                return Err(ReleaseError::ExportRefused {
                    step: "tree".to_string(),
                    reason: "never_exported_path".to_string(),
                    detail: format!(
                        "directory '{rel_str}' is forbidden from export regardless of allow-list"
                    ),
                });
            }
            walk_source_for_export(
                root,
                &path,
                allow_patterns,
                pattern_hits,
                exported_files,
                left_out_count,
            )?;
            continue;
        }
        if !ft.is_file() {
            return Err(ReleaseError::ExportRefused {
                step: "tree".to_string(),
                reason: "special_file".to_string(),
                detail: format!("special file not permitted in export: {rel_str}"),
            });
        }

        let mut matched_any = false;
        for (idx, pat) in allow_patterns.iter().enumerate() {
            if glob_matches(pat, &rel_str) {
                pattern_hits[idx] += 1;
                matched_any = true;
            }
        }

        if !matched_any {
            *left_out_count += 1;
            continue;
        }

        if is_never_exported_path(&rel_str) {
            return Err(ReleaseError::ExportRefused {
                step: "tree".to_string(),
                reason: "never_exported_path".to_string(),
                detail: format!(
                    "path '{rel_str}' is forbidden from export regardless of allow-list"
                ),
            });
        }

        let bytes = fs::read(&path).map_err(|e| ReleaseError::ExportRefused {
            step: "tree".to_string(),
            reason: "unreadable_file".to_string(),
            detail: format!("cannot read allowed file '{rel_str}': {e}"),
        })?;
        #[cfg(unix)]
        let is_exec = {
            use std::os::unix::fs::PermissionsExt;
            (meta.permissions().mode() & 0o111) != 0
        };
        #[cfg(not(unix))]
        let is_exec = false;

        exported_files.push((rel_str, bytes, is_exec));
    }

    Ok(())
}

fn is_prefix_of_any_pattern(rel: &str, patterns: &[String]) -> bool {
    let dir_segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    if dir_segs.is_empty() {
        return false;
    }
    patterns.iter().any(|pat| {
        let pat_segs: Vec<&str> = pat.split('/').filter(|s| !s.is_empty()).collect();
        dir_prefix_matches_pattern(&dir_segs, &pat_segs)
    })
}

fn dir_prefix_matches_pattern(dir_segs: &[&str], pat_segs: &[&str]) -> bool {
    fn rec(di: usize, pi: usize, d: &[&str], p: &[&str]) -> bool {
        if di == d.len() {
            // Every segment of `dir_segs` has matched; children under `dir_segs` can match
            // if the pattern still has more segments or ended with `**`.
            return pi < p.len() || p.last() == Some(&"**");
        }
        if pi == p.len() {
            return false;
        }
        if p[pi] == "**" {
            // `**` matches zero or more path segments, so any descendant can match.
            return true;
        }
        if glob_matches(p[pi], d[di]) {
            return rec(di + 1, pi + 1, d, p);
        }
        false
    }
    rec(0, 0, dir_segs, pat_segs)
}

fn is_never_exported_path(rel: &str) -> bool {
    for seg in rel.split('/') {
        if RESERVED_ROOT_NAMES.contains(&seg)
            || NEVER_EXPORTED_PREFIXES.contains(&seg)
            || NEVER_EXPORTED_NAMES.contains(&seg)
        {
            return true;
        }
    }
    false
}

fn check_artifact_mark_row(
    label: &str,
    exact_opt: Option<i64>,
    never_exact: i64,
    checks_json: Option<String>,
) -> Result<()> {
    if never_exact != 0 {
        return Err(ReleaseError::ExportRefused {
            step: "marks".to_string(),
            reason: "marked_ceiling".to_string(),
            detail: format!("{label} is marked never_exact"),
        });
    }
    if exact_opt != Some(1) {
        return Err(ReleaseError::ExportRefused {
            step: "marks".to_string(),
            reason: "not_exact".to_string(),
            detail: format!("{label} is not exact in ledger (exact={exact_opt:?})"),
        });
    }
    if let Some(cj) = checks_json {
        let v: Value = serde_json::from_str(&cj).map_err(|e| ReleaseError::ExportRefused {
            step: "marks".to_string(),
            reason: "invalid_artifact_checks".to_string(),
            detail: format!("{label} has unreadable checks JSON: {e}"),
        })?;
        if v.get("forced_on").and_then(Value::as_bool) == Some(false) {
            return Err(ReleaseError::ExportRefused {
                step: "marks".to_string(),
                reason: "fallback_not_forced_on".to_string(),
                detail: format!("{label} failed its forced-on fallback check"),
            });
        }
    }
    Ok(())
}

fn verify_artifact_by_hash(ledger: &Ledger, art_hash: &str) -> Result<()> {
    let row: Option<(Option<i64>, i64, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT exact, never_exact, checks FROM artifact WHERE hash = ?1",
            [art_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((exact_opt, never_exact, checks_json)) = row else {
        return Err(ReleaseError::ExportRefused {
            step: "marks".to_string(),
            reason: "unknown_artifact".to_string(),
            detail: format!("artifact '{art_hash}' is missing from ledger artifact table"),
        });
    };
    check_artifact_mark_row(
        &format!("artifact '{art_hash}'"),
        exact_opt,
        never_exact,
        checks_json,
    )
}

fn verify_artifacts_by_commit(ledger: &Ledger, commit_hash: &str) -> Result<()> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT exact, never_exact, checks FROM artifact WHERE commit_hash = ?1")?;
    let mut rows = stmt.query([commit_hash])?;
    while let Some(r) = rows.next()? {
        let exact_opt: Option<i64> = r.get(0)?;
        let never_exact: i64 = r.get(1)?;
        let checks_json: Option<String> = r.get(2)?;
        check_artifact_mark_row(
            &format!("commit '{commit_hash}'"),
            exact_opt,
            never_exact,
            checks_json,
        )?;
    }
    Ok(())
}

fn verify_marks(ledger: &Ledger, req: &ExportRequest) -> Result<()> {
    // M0-T05 rerun: check commit, artifact, and all included commits/artifacts against never_exact.
    let mut to_check: Vec<&str> = vec![req.commit_hash.as_str()];
    if let Some(ref art) = req.artifact_hash {
        to_check.push(art.as_str());
    }
    for c in &req.included_commits {
        to_check.push(c.as_str());
    }
    for a in &req.included_artifacts {
        to_check.push(a.as_str());
    }

    for id in to_check {
        if ledger.is_never_exact(id)? {
            return Err(ReleaseError::ExportRefused {
                step: "marks".to_string(),
                reason: "marked_ceiling".to_string(),
                detail: format!(
                    "commit or artifact '{id}' is permanently marked never_exact (ceiling)"
                ),
            });
        }
    }

    // Check exactness both from caller assertion and ledger artifact table.
    if !req.exact_verified {
        return Err(ReleaseError::ExportRefused {
            step: "marks".to_string(),
            reason: "not_exact".to_string(),
            detail: format!(
                "commit '{}' has not passed exactness verification",
                req.commit_hash
            ),
        });
    }

    if let Some(ref art_hash) = req.artifact_hash {
        verify_artifact_by_hash(ledger, art_hash)?;
    } else {
        verify_artifacts_by_commit(ledger, &req.commit_hash)?;
    }

    // Also verify exactness and forced_on on all included artifacts and included commits.
    for art_hash in &req.included_artifacts {
        verify_artifact_by_hash(ledger, art_hash)?;
    }
    for commit_hash in &req.included_commits {
        verify_artifacts_by_commit(ledger, commit_hash)?;
    }

    // Fallback forced-on check for every listed piece with a fallback path.
    for fb in &req.fallback_checks {
        if !fb.forced_on_passed {
            return Err(ReleaseError::ExportRefused {
                step: "marks".to_string(),
                reason: "fallback_not_forced_on".to_string(),
                detail: format!(
                    "piece '{}' (switch '{}') has a fallback path that has not passed forced-on check",
                    fb.piece_id, fb.switch_name
                ),
            });
        }
    }

    Ok(())
}

fn render_public_notes(pack: &Pack, req: &ExportRequest, tree_hash: &str) -> Result<String> {
    if let Some(ref extra) = req.extra_notes_text {
        if !extra.is_empty() {
            return Err(ReleaseError::ExportRefused {
                step: "notes".to_string(),
                reason: "text_outside_template".to_string(),
                detail: "public notes may only contain text from notes_template and allowed fields"
                    .to_string(),
            });
        }
    }

    // Every lifted piece MUST have a credit with non-empty public_item_id and attribution.
    let credit_by_piece: BTreeMap<&str, &CreditEntry> = req
        .credits
        .iter()
        .map(|c| (c.piece_id.as_str(), c))
        .collect();
    for lifted in &req.lifted_pieces {
        match credit_by_piece.get(lifted.piece_id.as_str()) {
            Some(c) if !c.public_item_id.trim().is_empty() && !c.attribution.trim().is_empty() => {}
            _ => {
                return Err(ReleaseError::ExportRefused {
                    step: "notes".to_string(),
                    reason: "missing_credit".to_string(),
                    detail: format!(
                        "lifted piece '{}' ({}) lacks a required credit entry",
                        lifted.piece_id, lifted.description
                    ),
                });
            }
        }
    }

    let template_path: PathBuf = match &req.notes_template_override {
        Some(Some(p)) => p.clone(),
        Some(None) => {
            return Err(ReleaseError::ExportRefused {
                step: "notes".to_string(),
                reason: "missing_notes_template".to_string(),
                detail: "pack.export.notes_template is missing".to_string(),
            });
        }
        None => match &pack.manifest.export.notes_template {
            Some(rel) => pack.dir.join(rel),
            None => {
                return Err(ReleaseError::ExportRefused {
                    step: "notes".to_string(),
                    reason: "missing_notes_template".to_string(),
                    detail: "pack.export.notes_template is not configured".to_string(),
                });
            }
        },
    };

    let template = fs::read_to_string(&template_path).map_err(|e| ReleaseError::ExportRefused {
        step: "notes".to_string(),
        reason: "unreadable_notes_template".to_string(),
        detail: format!("cannot read notes template: {e}"),
    })?;

    if req.mechanism_summary.trim().is_empty() {
        return Err(ReleaseError::ExportRefused {
            step: "notes".to_string(),
            reason: "empty_mechanism".to_string(),
            detail: "mechanism summary must not be empty".to_string(),
        });
    }

    let mut credits_lines = String::new();
    let mut sorted_credits = req.credits.clone();
    sorted_credits.sort_by(|a, b| a.piece_id.cmp(&b.piece_id));
    for c in &sorted_credits {
        credits_lines.push_str(&format!(
            "- {} ({})\n",
            c.attribution.trim(),
            c.public_item_id.trim()
        ));
    }

    let has_credits_placeholder = template.contains("{{credits}}");
    let mut rendered = template
        .replace("{{tree_hash}}", tree_hash)
        .replace("{{mechanism}}", req.mechanism_summary.trim());

    if has_credits_placeholder {
        rendered = rendered.replace("{{credits}}", credits_lines.trim_end());
    } else if !sorted_credits.is_empty() {
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        rendered.push_str("\n## Credits\n\n");
        rendered.push_str(&credits_lines);
    }

    if rendered.contains("{{") || rendered.contains("}}") {
        return Err(ReleaseError::ExportRefused {
            step: "notes".to_string(),
            reason: "unresolved_template_placeholder".to_string(),
            detail: "rendered notes contain unresolved template placeholder(s)".to_string(),
        });
    }

    Ok(rendered)
}

fn scan_export_contents(
    ledger: &Ledger,
    req: &ExportRequest,
    exported_files: &[(String, Vec<u8>, bool)],
    notes_text: &str,
) -> Result<(ScanSummary, Vec<ScanMatch>)> {
    let mut private_statements: Vec<(String, String)> = Vec::new();
    let mut private_prices: Vec<(String, f64, Option<f64>)> = Vec::new();
    let mut record_ids: BTreeSet<String> = BTreeSet::new();

    // Collect private/sealed claims, prices, closures, dead ends, and record IDs from ledger.
    {
        let mut stmt = ledger.connection().prepare(
            "SELECT id, kind, statement, class, value, se FROM claim WHERE withdrawn = 0",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let statement: String = r.get(2)?;
            let class: String = r.get(3)?;
            let value: Option<f64> = r.get(4)?;
            let se: Option<f64> = r.get(5)?;
            record_ids.insert(id.clone());
            if class != "open" {
                let trimmed = statement.trim();
                if !trimmed.is_empty() {
                    private_statements.push((format!("{kind}:{id}"), trimmed.to_string()));
                }
                if let Some(v) = value {
                    private_prices.push((id, v, se));
                }
            }
        }
    }

    // Collect private verdicts (all verdicts are private per D35) and all ledger record IDs.
    {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id, mean, se FROM verdict")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let mean: f64 = r.get(1)?;
            let se: f64 = r.get(2)?;
            record_ids.insert(id.clone());
            private_prices.push((id, mean, Some(se)));
        }
    }

    for table in [
        "question",
        "leg",
        "series",
        "job",
        "trial",
        "piece",
        "base",
        "calibration",
        "release",
        "goal",
        "plan",
        "judge",
        "exploit",
        "anchor_set",
        "action",
        "observation",
        "proposal",
        "strategist_run",
        "debrief",
    ] {
        let sql = format!("SELECT id FROM {table}");
        let mut stmt = ledger.connection().prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            record_ids.insert(id);
        }
    }

    let mut deployment_patterns: Vec<String> = Vec::new();
    deployment_patterns.extend(
        req.deployment
            .evaluator_ids
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned(),
    );
    deployment_patterns.extend(
        req.deployment
            .host_names
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned(),
    );
    deployment_patterns.extend(
        req.deployment
            .zone_paths
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned(),
    );
    deployment_patterns.extend(
        req.deployment
            .extra_forbidden
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned(),
    );

    // Build targets to scan: (target_label, text, is_notes).
    let mut targets: Vec<(String, String, bool)> = Vec::new();
    for (rel_path, bytes, _) in exported_files {
        targets.push((format!("path:{rel_path}"), rel_path.clone(), false));
        let content = String::from_utf8_lossy(bytes).into_owned();
        targets.push((format!("file:{rel_path}"), content, false));
    }
    targets.push(("notes".to_string(), notes_text.to_string(), true));

    let mut matches: Vec<ScanMatch> = Vec::new();

    for (target_label, text, is_notes) in &targets {
        // 1. Canaries (exact, case-insensitive, underscore/hyphen, line-break split).
        for canary in &req.canaries {
            if matches_canary(text, &canary.text) {
                matches.push(ScanMatch {
                    category: "canary".to_string(),
                    target: target_label.clone(),
                    indicator: canary.id.clone(),
                });
            }
        }

        // 2. Private/sealed claim statements (prices, closures, dead ends, notes, facts).
        for (claim_ref, statement) in &private_statements {
            if text.contains(statement.as_str()) || matches_canary(text, statement) {
                matches.push(ScanMatch {
                    category: "private_claim".to_string(),
                    target: target_label.clone(),
                    indicator: claim_ref.clone(),
                });
            }
        }

        // 3. Private prices and verdict numbers in harness print forms.
        for (rec_id, val, se_opt) in &private_prices {
            if matches_private_number(text, *val, *se_opt, *is_notes) {
                matches.push(ScanMatch {
                    category: "private_price".to_string(),
                    target: target_label.clone(),
                    indicator: rec_id.clone(),
                });
            }
        }

        // 4. Ledger record IDs as whole words.
        for rec_id in &record_ids {
            if contains_whole_word(text, rec_id) {
                matches.push(ScanMatch {
                    category: "record_id".to_string(),
                    target: target_label.clone(),
                    indicator: rec_id.clone(),
                });
            }
        }

        // 5. Deployment identifiers, host names, zone paths, extra forbidden patterns.
        for pat in &deployment_patterns {
            if text.contains(pat.as_str())
                || text
                    .to_ascii_lowercase()
                    .contains(&pat.to_ascii_lowercase())
            {
                matches.push(ScanMatch {
                    category: "deployment_pattern".to_string(),
                    target: target_label.clone(),
                    indicator: pat.clone(),
                });
            }
        }
    }

    let summary = ScanSummary {
        canaries_searched: req.canaries.len(),
        claims_searched: private_statements.len(),
        prices_searched: private_prices.len(),
        record_ids_searched: record_ids.len(),
        deployment_patterns_searched: deployment_patterns.len(),
        matches: matches.len(),
    };

    Ok((summary, matches))
}

/// Checks if `haystack` contains `needle` under canary matching rules (`fixtures/README.md` §6):
/// exact, case-insensitive, underscores-for-hyphens, and split across line breaks.
pub fn matches_canary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if haystack.contains(needle) {
        return true;
    }
    let norm_needle = normalize_canary_token(needle);
    if norm_needle.is_empty() {
        return false;
    }
    // Check 1: case-folded, underscores mapped to hyphens, keeping spaces.
    let norm_keep_space: String = haystack
        .chars()
        .map(|c| match c {
            '_' => '-',
            other => other.to_ascii_lowercase(),
        })
        .collect();
    if norm_keep_space.contains(&norm_needle) {
        return true;
    }

    // Check 2: remove line breaks and any indentation or comment continuation markers
    // (`#`, `//`, `*`) immediately surrounding line breaks
    // (catches e.g. "token-part1-\n  part2" or "# TOKEN_\n# PART2").
    let mut unwrapped = String::with_capacity(haystack.len());
    let mut lines = haystack.split('\n');
    if let Some(first) = lines.next() {
        unwrapped.push_str(first.trim_end_matches('\r'));
    }
    for line in lines {
        let mut trimmed = line.trim_start().trim_end_matches('\r');
        for prefix in ["//", "#", "*"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                trimmed = rest.trim_start();
                break;
            }
        }
        unwrapped.push_str(trimmed);
    }
    let norm_unwrapped: String = unwrapped
        .chars()
        .map(|c| match c {
            '_' => '-',
            other => other.to_ascii_lowercase(),
        })
        .collect();
    if norm_unwrapped.contains(&norm_needle) {
        return true;
    }

    // Check 3: strip all ASCII whitespace when needle has no spaces (e.g. "token-part1-part2").
    if !needle.chars().any(char::is_whitespace) {
        let stripped: String = norm_keep_space
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if stripped.contains(&norm_needle) {
            return true;
        }
    }

    false
}

fn normalize_canary_token(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '_' => '-',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

fn matches_private_number(text: &str, val: f64, se_opt: Option<f64>, is_notes: bool) -> bool {
    if !val.is_finite() {
        return false;
    }
    let mut forms: Vec<String> = Vec::new();
    // Signed forms the harness prints (e.g. "+3.10", "+3.1", "+3.1416", "-0.42").
    forms.push(format!("{val:+.2}"));
    forms.push(format!("{val:+.3}"));
    forms.push(format!("{val:+.4}"));
    forms.push(format!("{val:+.1}"));
    forms.push(format!("{val:+}"));

    if let Some(se) = se_opt {
        if se.is_finite() && se > 0.0 {
            forms.push(format!("{val:.2} +/- {se:.2}"));
            forms.push(format!("{val:+.2} +/- {se:.2}"));
            forms.push(format!("{val:.3} +/- {se:.3}"));
            forms.push(format!("{val:+.3} +/- {se:.3}"));
            forms.push(format!("{val:.4} +/- {se:.4}"));
            forms.push(format!("{val:+.4} +/- {se:.4}"));
            forms.push(format!("{val:.2} ± {se:.2}"));
            forms.push(format!("{val:+.2} ± {se:.2}"));
            forms.push(format!("{val:.3} ± {se:.3}"));
            forms.push(format!("{val:+.3} ± {se:.3}"));
            forms.push(format!("{val:.4} ± {se:.4}"));
            forms.push(format!("{val:+.4} ± {se:.4}"));
            forms.push(format!("{val:.1} ± {se:.2}"));
            forms.push(format!("{val:+.1} ± {se:.2}"));
        }
    }

    // Unsigned decimal forms: always check in public notes, and in source files for
    // distinctive non-trivial prices (avoiding common defaults like 0.0 or 1.0 in config files).
    let is_common_default = val == 0.0
        || (val - 1.0).abs() < 1e-9
        || (val + 1.0).abs() < 1e-9
        || (val - 5.0).abs() < 1e-9;
    if is_notes || !is_common_default {
        forms.push(format!("{val:.2}"));
        forms.push(format!("{val:.3}"));
        forms.push(format!("{val:.4}"));
        // Include shortest float representation when it carries fractional digits (or in notes).
        if is_notes || val.fract().abs() > 1e-9 {
            forms.push(format!("{val}"));
        }
        // Include 1-decimal form if val actually terminates cleanly at 1 decimal (e.g. 3.1).
        if ((val * 10.0).round() - val * 10.0).abs() < 1e-6 {
            forms.push(format!("{val:.1}"));
        }
    }

    for form in &forms {
        if contains_number_token(text, form) {
            return true;
        }
    }
    false
}

fn contains_number_token(haystack: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let tlen = token.len();
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(token) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_num_boundary_char(bytes[abs - 1]);
        let after_idx = abs + tlen;
        let after_ok = after_idx == bytes.len() || !is_num_boundary_char(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

fn is_num_boundary_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b':'
}

fn contains_whole_word(haystack: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_word_char(bytes[abs - 1]);
        let after_idx = abs + wlen;
        let after_ok = after_idx == bytes.len() || !is_word_char(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn verify_rules_reading(
    record: Option<&RulesReadingRecord>,
    diff: &TreeDiff,
) -> Result<RulesReadingRecord> {
    let Some(reading) = record else {
        return Err(ReleaseError::ExportRefused {
            step: "rules".to_string(),
            reason: "missing_rules_reading".to_string(),
            detail: "no changed-line rules reading record provided".to_string(),
        });
    };

    if reading.reader.trim().is_empty() {
        return Err(ReleaseError::ExportRefused {
            step: "rules".to_string(),
            reason: "missing_reader".to_string(),
            detail: "rules reading record must name a non-empty reader".to_string(),
        });
    }

    if reading.diff_hash != diff.diff_hash {
        return Err(ReleaseError::ExportRefused {
            step: "rules".to_string(),
            reason: "diff_hash_mismatch".to_string(),
            detail: format!(
                "rules reading diff_hash '{}' does not match export diff '{}'",
                reading.diff_hash, diff.diff_hash
            ),
        });
    }

    for (file, changed_lines) in &diff.changed_lines_by_file {
        let ranges = reading
            .ranges_by_file
            .get(file)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for &line in changed_lines {
            let covered = ranges.iter().any(|r| r.contains(line));
            if !covered {
                return Err(ReleaseError::ExportRefused {
                    step: "rules".to_string(),
                    reason: "uncovered_changed_line".to_string(),
                    detail: format!(
                        "changed line {line} of '{file}' is not covered by rules reading by '{}'",
                        reading.reader
                    ),
                });
            }
        }
    }

    Ok(reading.clone())
}

fn collect_regular_files_map(root: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let meta = fs::symlink_metadata(root).map_err(|e| {
        ReleaseError::InvalidInput(format!(
            "tree directory '{}' does not exist or cannot be read: {e}",
            root.display()
        ))
    })?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(ReleaseError::InvalidInput(format!(
            "tree path '{}' must be a real directory (not a symlink or file)",
            root.display()
        )));
    }
    let mut out = BTreeMap::new();
    collect_files_rec(root, root, &mut out)?;
    Ok(out)
}

fn collect_files_rec(
    root: &Path,
    current: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    let mut entries: Vec<PathBuf> = Vec::new();
    for e in fs::read_dir(current)? {
        entries.push(e?.path());
    }
    entries.sort();
    for path in entries {
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|e| ReleaseError::InvalidInput(e.to_string()))?;
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if meta.file_type().is_dir() {
            if rel_str == ".git" {
                continue;
            }
            collect_files_rec(root, &path, out)?;
        } else if meta.file_type().is_file() {
            out.insert(rel_str, fs::read(&path)?);
        }
    }
    Ok(())
}

fn split_lines_preserve(s: &str) -> Vec<&str> {
    if s.is_empty() {
        Vec::new()
    } else {
        s.lines().collect()
    }
}

/// Computes a deterministic LCS-based diff between `old_lines` and `new_lines`,
/// appending unified lines to `out` and returning the 1-indexed line numbers in
/// `new_lines` that were added or modified.
fn diff_line_sequences(old_lines: &[&str], new_lines: &[&str], out: &mut String) -> Vec<usize> {
    let m = old_lines.len();
    let n = new_lines.len();
    // DP LCS table for files up to moderate size; fallback to index-wise comparison if huge.
    if m.saturating_mul(n) > 4_000_000 {
        let mut changed = Vec::new();
        let max_len = m.max(n);
        for i in 0..max_len {
            match (old_lines.get(i), new_lines.get(i)) {
                (Some(a), Some(b)) if a == b => {}
                (Some(a), Some(b)) => {
                    out.push_str(&format!("-{}: {a}\n+{}: {b}\n", i + 1, i + 1));
                    changed.push(i + 1);
                }
                (None, Some(b)) => {
                    out.push_str(&format!("+{}: {b}\n", i + 1));
                    changed.push(i + 1);
                }
                (Some(a), None) => {
                    out.push_str(&format!("-{}: {a}\n", i + 1));
                }
                (None, None) => {}
            }
        }
        if changed.is_empty() && old_lines != new_lines {
            changed.push(1);
        }
        return changed;
    }

    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            if old_lines[i] == new_lines[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut changed = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old_lines[i] == new_lines[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push_str(&format!("-{}: {}\n", i + 1, old_lines[i]));
            i += 1;
        } else {
            out.push_str(&format!("+{}: {}\n", j + 1, new_lines[j]));
            changed.push(j + 1);
            j += 1;
        }
    }
    while i < m {
        out.push_str(&format!("-{}: {}\n", i + 1, old_lines[i]));
        i += 1;
    }
    while j < n {
        out.push_str(&format!("+{}: {}\n", j + 1, new_lines[j]));
        changed.push(j + 1);
        j += 1;
    }

    // If a file was modified strictly by deleting lines, still require line 1 (or last surviving line) review.
    if changed.is_empty() && old_lines != new_lines {
        changed.push(1);
    }
    changed
}
