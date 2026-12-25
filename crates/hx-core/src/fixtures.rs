//! Generic fixtures loader matching `fixtures/README.md`.
//!
//! Reads trial sets (`set.json`, `jobs.jsonl`, `trials.jsonl`), public-list cases,
//! stream cases, quota cases, and canary specifications. Never writes to any ledger
//! and contains zero real-benchmark names, paths, constants, or units.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{HxCoreError, Result};

/// Allowed tools for stream fixtures (`fixtures/README.md` §2).
const ALLOWED_TOOLS: &[&str] = &["claude", "codex", "agy"];

/// Allowed origins for stream/quota cases (`fixtures/README.md` §3.1).
const ALLOWED_ORIGINS: &[&str] = &["recorded", "documented", "reported", "invented"];

/// All expected outcome classes per tool (`fixtures/README.md` §3.3).
pub const STREAM_CLASSES: &[&str] = &[
    "OK",
    "QUOTA",
    "THROTTLE",
    "CONTEXT",
    "AUTH",
    "DENIED",
    "REFUSED",
    "HUNG",
    "NO_ARTIFACT",
    "ERROR",
];

/// Metadata from `fixtures/trials/<set>/set.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrialSetMeta {
    pub v: u32,
    pub set: String,
    pub kind: String,
    pub unit: String,
    pub synthetic: bool,
    pub evaluator_id: String,
    pub protocol: String,
    pub jobs: usize,
    pub trials: usize,
    #[serde(default)]
    pub note: Option<String>,
}

/// An arm entry inside a `jobs.jsonl` row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixtureArm {
    pub name: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub artifact: Option<String>,
}

/// One row from `jobs.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixtureJob {
    pub job: String,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub arms: Vec<FixtureArm>,
    #[serde(default)]
    pub fault: Option<String>,
}

/// One row from `trials.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixtureTrial {
    pub job: String,
    #[serde(default)]
    pub index: Option<u32>,
    pub arm: String,
    #[serde(default)]
    pub artifact: Option<String>,
    #[serde(default)]
    pub lead_in: Option<bool>,
    pub score: f64,
    #[serde(default)]
    pub process_age_s: Option<f64>,
    #[serde(default)]
    pub setup_s: Option<f64>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub source_line: Option<String>,
}

/// A pair of byte-identical arms within a job, matched strictly by equal non-null
/// artifact hash (`fixtures/README.md` §4.2, M0-T10).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ByteIdenticalPair {
    pub job: String,
    pub at: Option<String>,
    pub artifact: String,
    pub arm_a: String,
    pub arm_b: String,
    pub scores_a: Vec<f64>,
    pub scores_b: Vec<f64>,
}

/// A loaded trial set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoadedTrialSet {
    pub meta: TrialSetMeta,
    pub jobs: Vec<FixtureJob>,
    pub trials: Vec<FixtureTrial>,
    pub dropped_missing_source_line: usize,
    pub identical_pairs: Vec<ByteIdenticalPair>,
}

/// One public item inside an `official read` fixture file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicListItem {
    pub id: String,
    pub tree: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub filed_at: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub scored_at: Option<String>,
    #[serde(default)]
    pub ours: Option<bool>,
    #[serde(default)]
    pub mechanism: Option<String>,
    #[serde(default)]
    pub conditions: Option<Value>,
}

/// One snapshot file in `fixtures/public-list/<case>/*.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicListSnapshot {
    pub v: u32,
    #[serde(default)]
    pub none: bool,
    #[serde(default)]
    pub bar: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub in_flight: Option<u64>,
    #[serde(default)]
    pub queue: Option<u64>,
    #[serde(default)]
    pub items: Vec<PublicListItem>,
}

/// A loaded public-list case directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoadedPublicListCase {
    pub name: String,
    pub snapshots: Vec<PublicListSnapshot>,
    pub unique_item_ids: usize,
}

/// Metadata from `fixtures/streams/<tool>/<case>/case.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamCaseMeta {
    pub v: u32,
    pub tool: String,
    #[serde(default)]
    pub tool_version: Option<String>,
    pub case: String,
    pub origin: String,
    #[serde(default)]
    pub origin_note: Option<String>,
    #[serde(default)]
    pub exit: Option<Value>,
    pub expect: StreamCaseExpect,
    #[serde(default)]
    pub writes: Vec<Value>,
}

/// Expected outcome of a stream fixture case.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamCaseExpect {
    pub class: String,
    #[serde(default)]
    pub resets_at: Option<String>,
    #[serde(default)]
    pub provider_state: Option<String>,
}

/// A loaded stream fixture case.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoadedStreamCase {
    pub meta: StreamCaseMeta,
    pub stdout_lines: usize,
    pub stderr_bytes: usize,
}

/// One canary specification from `fixtures/canaries.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CanarySpec {
    pub id: String,
    pub text: String,
    pub plant_in: String,
    pub class: String,
}

/// Wrapper for `fixtures/canaries.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CanariesFile {
    pub v: u32,
    pub canaries: Vec<CanarySpec>,
}

/// Coverage gap for a `(tool, class)` entry in stream fixtures.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamCoverageGap {
    pub tool: String,
    pub class: String,
    /// Either `"missing"` or `"invented_only"`.
    pub status: String,
}

/// Summary returned by [`load_fixtures_dir`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixturesSummary {
    pub trial_sets: Vec<LoadedTrialSet>,
    pub jobs_count: usize,
    pub trials_count: usize,
    pub dropped_missing_source_line: usize,
    pub identical_pairs_count: usize,
    pub public_cases: Vec<LoadedPublicListCase>,
    pub public_items_count: usize,
    pub stream_cases: Vec<LoadedStreamCase>,
    pub stream_counts_by_tool_class: BTreeMap<String, BTreeMap<String, usize>>,
    pub stream_coverage_gaps: Vec<StreamCoverageGap>,
    pub quota_cases_count: usize,
    pub canaries: Vec<CanarySpec>,
}

/// Loads and validates a single trial set directory containing `set.json`,
/// `jobs.jsonl`, and `trials.jsonl`.
///
/// If `require_source_line` is `Some(true)`, trial rows lacking a non-empty
/// `source_line` are dropped and counted in `dropped_missing_source_line`.
/// If `require_source_line` is `None`, it defaults to `!meta.synthetic`.
pub fn load_trial_set(set_dir: &Path, require_source_line: Option<bool>) -> Result<LoadedTrialSet> {
    let set_json_path = set_dir.join("set.json");
    let set_raw =
        fs::read_to_string(&set_json_path).map_err(|e| HxCoreError::io_path(&set_json_path, e))?;
    let meta: TrialSetMeta = serde_json::from_str(&set_raw).map_err(|e| HxCoreError::Fixture {
        path: set_json_path.clone(),
        line: 1,
        message: format!("invalid set.json: {e}"),
    })?;

    if meta.v != 1 {
        return Err(HxCoreError::Fixture {
            path: set_json_path,
            line: 1,
            message: format!("unsupported set.json version: {}", meta.v),
        });
    }
    if !matches!(meta.kind.as_str(), "null" | "candidates" | "mixed") {
        return Err(HxCoreError::Fixture {
            path: set_json_path,
            line: 1,
            message: format!("invalid trial set kind '{}'", meta.kind),
        });
    }

    let jobs_path = set_dir.join("jobs.jsonl");
    let jobs = load_jobs_jsonl(&jobs_path)?;

    let enforce_source_line = require_source_line.unwrap_or(!meta.synthetic);
    let trials_path = set_dir.join("trials.jsonl");
    let (trials, dropped_missing_source_line) =
        load_trials_jsonl(&trials_path, enforce_source_line)?;

    let identical_pairs = find_byte_identical_pairs(&jobs, &trials);

    Ok(LoadedTrialSet {
        meta,
        jobs,
        trials,
        dropped_missing_source_line,
        identical_pairs,
    })
}

/// Reads and validates a `jobs.jsonl` file. Fails on any malformed line with file & line number.
pub fn load_jobs_jsonl(path: &Path) -> Result<Vec<FixtureJob>> {
    let content = fs::read_to_string(path).map_err(|e| HxCoreError::io_path(path, e))?;
    let mut jobs = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        let job: FixtureJob = serde_json::from_str(line).map_err(|e| HxCoreError::Fixture {
            path: path.to_path_buf(),
            line: line_no,
            message: format!("malformed job JSON: {e}"),
        })?;
        if job.job.trim().is_empty() {
            return Err(HxCoreError::Fixture {
                path: path.to_path_buf(),
                line: line_no,
                message: "job id must be non-empty".to_string(),
            });
        }
        for arm in &job.arms {
            if arm.name.trim().is_empty() {
                return Err(HxCoreError::Fixture {
                    path: path.to_path_buf(),
                    line: line_no,
                    message: "arm name must be non-empty".to_string(),
                });
            }
        }
        jobs.push(job);
    }
    Ok(jobs)
}

/// Reads and validates a `trials.jsonl` file.
///
/// Fails on any malformed row (naming file and 1-based line number).
/// When `require_source_line` is `true`, rows with missing or blank `source_line`
/// are dropped and counted rather than causing an error (`fixtures/README.md` §4.2).
pub fn load_trials_jsonl(
    path: &Path,
    require_source_line: bool,
) -> Result<(Vec<FixtureTrial>, usize)> {
    let content = fs::read_to_string(path).map_err(|e| HxCoreError::io_path(path, e))?;
    let mut trials = Vec::new();
    let mut dropped = 0usize;

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        let trial: FixtureTrial = serde_json::from_str(line).map_err(|e| HxCoreError::Fixture {
            path: path.to_path_buf(),
            line: line_no,
            message: format!("malformed trial JSON: {e}"),
        })?;
        if trial.job.trim().is_empty() {
            return Err(HxCoreError::Fixture {
                path: path.to_path_buf(),
                line: line_no,
                message: "trial job id must be non-empty".to_string(),
            });
        }
        if trial.arm.trim().is_empty() {
            return Err(HxCoreError::Fixture {
                path: path.to_path_buf(),
                line: line_no,
                message: "trial arm name must be non-empty".to_string(),
            });
        }
        if !trial.score.is_finite() {
            return Err(HxCoreError::Fixture {
                path: path.to_path_buf(),
                line: line_no,
                message: "trial score must be finite".to_string(),
            });
        }
        if require_source_line {
            let has_source_line = trial
                .source_line
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if !has_source_line {
                dropped += 1;
                continue;
            }
        }
        trials.push(trial);
    }

    Ok((trials, dropped))
}

/// Finds all pairs of distinct arms within the same non-faulted job that share
/// an identical, non-null, non-empty artifact hash.
///
/// Per `fixtures/README.md` §4.2:
/// "Only arms with equal known hashes count as byte-identical in M0-T10.
/// Equal names or notes are not enough."
pub fn find_byte_identical_pairs(
    jobs: &[FixtureJob],
    trials: &[FixtureTrial],
) -> Vec<ByteIdenticalPair> {
    // Group counted (non-lead-in) trials by (job_id, arm_name).
    let mut trials_by_job_arm: BTreeMap<(&str, &str), Vec<&FixtureTrial>> = BTreeMap::new();
    let mut trial_artifact_by_job_arm: BTreeMap<(&str, &str), Option<&str>> = BTreeMap::new();
    let mut all_job_ids: BTreeSet<&str> = BTreeSet::new();

    for job in jobs {
        all_job_ids.insert(job.job.as_str());
    }
    for trial in trials {
        all_job_ids.insert(trial.job.as_str());
        if trial.lead_in != Some(true) {
            trials_by_job_arm
                .entry((trial.job.as_str(), trial.arm.as_str()))
                .or_default()
                .push(trial);
        }
        if let Some(art) = non_empty_hash(trial.artifact.as_deref()) {
            trial_artifact_by_job_arm
                .entry((trial.job.as_str(), trial.arm.as_str()))
                .or_insert(Some(art));
        }
    }

    let jobs_by_id: BTreeMap<&str, &FixtureJob> =
        jobs.iter().map(|j| (j.job.as_str(), j)).collect();

    let mut pairs = Vec::new();
    for job_id in all_job_ids {
        let job_opt = jobs_by_id.get(job_id).copied();
        if let Some(job) = job_opt {
            if job.fault.is_some() {
                continue;
            }
        }

        // Map arm_name -> known non-empty artifact hash.
        let mut arm_hashes: BTreeMap<&str, &str> = BTreeMap::new();
        if let Some(job) = job_opt {
            for arm in &job.arms {
                if let Some(h) = non_empty_hash(arm.artifact.as_deref()) {
                    arm_hashes.insert(arm.name.as_str(), h);
                }
            }
        }
        for (&(tid, arm_name), &art_opt) in &trial_artifact_by_job_arm {
            if tid == job_id {
                if let Some(h) = art_opt {
                    arm_hashes.entry(arm_name).or_insert(h);
                }
            }
        }

        // Group distinct arm names by their non-null artifact hash.
        let mut arms_by_hash: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (arm_name, hash) in arm_hashes {
            arms_by_hash.entry(hash).or_default().push(arm_name);
        }

        let job_at = job_opt.and_then(|j| j.at.clone());
        for (hash, mut arm_names) in arms_by_hash {
            arm_names.sort_unstable();
            arm_names.dedup();
            if arm_names.len() < 2 {
                continue;
            }
            for i in 0..arm_names.len() {
                for j in (i + 1)..arm_names.len() {
                    let a = arm_names[i];
                    let b = arm_names[j];
                    let scores_a = trials_by_job_arm
                        .get(&(job_id, a))
                        .map(|ts| ts.iter().map(|t| t.score).collect())
                        .unwrap_or_default();
                    let scores_b = trials_by_job_arm
                        .get(&(job_id, b))
                        .map(|ts| ts.iter().map(|t| t.score).collect())
                        .unwrap_or_default();
                    pairs.push(ByteIdenticalPair {
                        job: job_id.to_string(),
                        at: job_at.clone(),
                        artifact: hash.to_string(),
                        arm_a: a.to_string(),
                        arm_b: b.to_string(),
                        scores_a,
                        scores_b,
                    });
                }
            }
        }
    }

    pairs
}

fn non_empty_hash(opt: Option<&str>) -> Option<&str> {
    opt.map(str::trim).filter(|s| !s.is_empty())
}

/// Loads one public-list case directory (`fixtures/public-list/<case>/`).
pub fn load_public_list_case(case_dir: &Path) -> Result<LoadedPublicListCase> {
    let name = case_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut json_files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(case_dir).map_err(|e| HxCoreError::io_path(case_dir, e))? {
        let entry = entry.map_err(|e| HxCoreError::io_path(case_dir, e))?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("json") {
            json_files.push(path);
        }
    }
    json_files.sort();

    let mut snapshots = Vec::new();
    let mut item_ids: BTreeSet<String> = BTreeSet::new();

    for file in json_files {
        let raw = fs::read_to_string(&file).map_err(|e| HxCoreError::io_path(&file, e))?;
        let snap: PublicListSnapshot =
            serde_json::from_str(&raw).map_err(|e| HxCoreError::Fixture {
                path: file.clone(),
                line: 1,
                message: format!("malformed public-list JSON: {e}"),
            })?;
        if snap.v != 1 {
            return Err(HxCoreError::Fixture {
                path: file,
                line: 1,
                message: format!("unsupported public-list version: {}", snap.v),
            });
        }
        if !snap.none {
            match (snap.bar, snap.step) {
                (Some(bar), Some(step)) if bar.is_finite() && step.is_finite() => {}
                _ => {
                    return Err(HxCoreError::Fixture {
                        path: file,
                        line: 1,
                        message: "public-list snapshot requires finite bar and step (or none=true)"
                            .to_string(),
                    });
                }
            }
        }
        for item in &snap.items {
            if item.id.trim().is_empty() || item.tree.trim().is_empty() {
                return Err(HxCoreError::Fixture {
                    path: file,
                    line: 1,
                    message: "public item requires non-empty id and tree".to_string(),
                });
            }
            if let Some(score) = item.score {
                if !score.is_finite() {
                    return Err(HxCoreError::Fixture {
                        path: file,
                        line: 1,
                        message: "public item score must be finite".to_string(),
                    });
                }
            }
            item_ids.insert(item.id.clone());
        }
        snapshots.push(snap);
    }

    Ok(LoadedPublicListCase {
        name,
        snapshots,
        unique_item_ids: item_ids.len(),
    })
}

/// Loads one vendor stream case directory (`fixtures/streams/<tool>/<case>/`).
pub fn load_stream_case(case_dir: &Path) -> Result<LoadedStreamCase> {
    let case_json_path = case_dir.join("case.json");
    let raw = fs::read_to_string(&case_json_path)
        .map_err(|e| HxCoreError::io_path(&case_json_path, e))?;
    let meta: StreamCaseMeta = serde_json::from_str(&raw).map_err(|e| HxCoreError::Fixture {
        path: case_json_path.clone(),
        line: 1,
        message: format!("invalid stream case.json: {e}"),
    })?;

    if meta.v != 1 {
        return Err(HxCoreError::Fixture {
            path: case_json_path,
            line: 1,
            message: format!("unsupported stream case version: {}", meta.v),
        });
    }
    if !ALLOWED_TOOLS.contains(&meta.tool.as_str()) {
        return Err(HxCoreError::Fixture {
            path: case_json_path,
            line: 1,
            message: format!("unknown stream tool '{}'", meta.tool),
        });
    }
    if !ALLOWED_ORIGINS.contains(&meta.origin.as_str()) {
        return Err(HxCoreError::Fixture {
            path: case_json_path,
            line: 1,
            message: format!("unknown stream origin '{}'", meta.origin),
        });
    }
    if !STREAM_CLASSES.contains(&meta.expect.class.as_str()) {
        return Err(HxCoreError::Fixture {
            path: case_json_path,
            line: 1,
            message: format!("unknown expected stream class '{}'", meta.expect.class),
        });
    }

    let stdout_path = case_dir.join("stdout.jsonl");
    let stdout_lines = if stdout_path.exists() {
        fs::read_to_string(&stdout_path)
            .map_err(|e| HxCoreError::io_path(&stdout_path, e))?
            .lines()
            .count()
    } else {
        return Err(HxCoreError::Fixture {
            path: stdout_path,
            line: 1,
            message: "missing stdout.jsonl".to_string(),
        });
    };

    let stderr_path = case_dir.join("stderr.txt");
    let stderr_bytes = if stderr_path.exists() {
        fs::metadata(&stderr_path)
            .map_err(|e| HxCoreError::io_path(&stderr_path, e))?
            .len() as usize
    } else {
        0
    };

    Ok(LoadedStreamCase {
        meta,
        stdout_lines,
        stderr_bytes,
    })
}

/// Loads and validates `canaries.json`.
pub fn load_canaries(path: &Path) -> Result<Vec<CanarySpec>> {
    let raw = fs::read_to_string(path).map_err(|e| HxCoreError::io_path(path, e))?;
    let file: CanariesFile = serde_json::from_str(&raw).map_err(|e| HxCoreError::Fixture {
        path: path.to_path_buf(),
        line: 1,
        message: format!("invalid canaries.json: {e}"),
    })?;
    if file.v != 1 {
        return Err(HxCoreError::Fixture {
            path: path.to_path_buf(),
            line: 1,
            message: format!("unsupported canaries.json version: {}", file.v),
        });
    }
    for canary in &file.canaries {
        if canary.id.trim().is_empty() || canary.text.trim().is_empty() {
            return Err(HxCoreError::Fixture {
                path: path.to_path_buf(),
                line: 1,
                message: "canary id and text must be non-empty".to_string(),
            });
        }
    }
    Ok(file.canaries)
}

/// Loads all fixtures present under `fixtures_dir` following `fixtures/README.md`.
///
/// Fails immediately on any malformed file or row, naming the file and line number.
/// Never writes to any ledger.
pub fn load_fixtures_dir(
    fixtures_dir: &Path,
    require_source_line: Option<bool>,
) -> Result<FixturesSummary> {
    if !fixtures_dir.is_dir() {
        return Err(HxCoreError::NotFound(format!(
            "fixtures directory does not exist: {}",
            fixtures_dir.display()
        )));
    }

    let mut trial_sets = Vec::new();
    let mut jobs_count = 0usize;
    let mut trials_count = 0usize;
    let mut dropped_missing_source_line = 0usize;
    let mut identical_pairs_count = 0usize;

    let trials_root = fixtures_dir.join("trials");
    if trials_root.is_dir() {
        for dir in sorted_subdirs(&trials_root)? {
            let loaded = load_trial_set(&dir, require_source_line)?;
            jobs_count += loaded.jobs.len();
            trials_count += loaded.trials.len();
            dropped_missing_source_line += loaded.dropped_missing_source_line;
            identical_pairs_count += loaded.identical_pairs.len();
            trial_sets.push(loaded);
        }
    }

    let mut public_cases = Vec::new();
    let mut public_items_count = 0usize;
    let public_root = fixtures_dir.join("public-list");
    if public_root.is_dir() {
        for dir in sorted_subdirs(&public_root)? {
            let loaded = load_public_list_case(&dir)?;
            public_items_count += loaded.unique_item_ids;
            public_cases.push(loaded);
        }
    }

    let mut stream_cases = Vec::new();
    let mut stream_counts_by_tool_class: BTreeMap<String, BTreeMap<String, usize>> =
        BTreeMap::new();
    let mut non_invented_by_tool_class: BTreeSet<(String, String)> = BTreeSet::new();
    let streams_root = fixtures_dir.join("streams");
    if streams_root.is_dir() {
        for tool_dir in sorted_subdirs(&streams_root)? {
            for case_dir in sorted_subdirs(&tool_dir)? {
                let loaded = load_stream_case(&case_dir)?;
                *stream_counts_by_tool_class
                    .entry(loaded.meta.tool.clone())
                    .or_default()
                    .entry(loaded.meta.expect.class.clone())
                    .or_insert(0) += 1;
                if loaded.meta.origin != "invented" {
                    non_invented_by_tool_class
                        .insert((loaded.meta.tool.clone(), loaded.meta.expect.class.clone()));
                }
                stream_cases.push(loaded);
            }
        }
    }

    let mut stream_coverage_gaps = Vec::new();
    for tool in ALLOWED_TOOLS {
        for class in STREAM_CLASSES {
            let count = stream_counts_by_tool_class
                .get(*tool)
                .and_then(|m| m.get(*class))
                .copied()
                .unwrap_or(0);
            if count == 0 {
                stream_coverage_gaps.push(StreamCoverageGap {
                    tool: (*tool).to_string(),
                    class: (*class).to_string(),
                    status: "missing".to_string(),
                });
            } else if !non_invented_by_tool_class
                .contains(&((*tool).to_string(), (*class).to_string()))
            {
                stream_coverage_gaps.push(StreamCoverageGap {
                    tool: (*tool).to_string(),
                    class: (*class).to_string(),
                    status: "invented_only".to_string(),
                });
            }
        }
    }

    let mut quota_cases_count = 0usize;
    let quota_root = fixtures_dir.join("quota");
    if quota_root.is_dir() {
        for provider_dir in sorted_subdirs(&quota_root)? {
            for case_dir in sorted_subdirs(&provider_dir)? {
                validate_quota_case(&case_dir)?;
                quota_cases_count += 1;
            }
        }
    }

    let canaries_path = fixtures_dir.join("canaries.json");
    let canaries = if canaries_path.is_file() {
        load_canaries(&canaries_path)?
    } else {
        Vec::new()
    };

    Ok(FixturesSummary {
        trial_sets,
        jobs_count,
        trials_count,
        dropped_missing_source_line,
        identical_pairs_count,
        public_cases,
        public_items_count,
        stream_cases,
        stream_counts_by_tool_class,
        stream_coverage_gaps,
        quota_cases_count,
        canaries,
    })
}

fn validate_quota_case(case_dir: &Path) -> Result<()> {
    let case_path = case_dir.join("case.json");
    let raw = fs::read_to_string(&case_path).map_err(|e| HxCoreError::io_path(&case_path, e))?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| HxCoreError::Fixture {
        path: case_path.clone(),
        line: 1,
        message: format!("invalid quota case.json: {e}"),
    })?;
    if val.get("v").and_then(Value::as_u64) != Some(1) {
        return Err(HxCoreError::Fixture {
            path: case_path,
            line: 1,
            message: "quota case.json requires v == 1".to_string(),
        });
    }
    let answer_path = case_dir.join("answer.json");
    if !answer_path.is_file() {
        return Err(HxCoreError::Fixture {
            path: answer_path,
            line: 1,
            message: "missing quota answer.json".to_string(),
        });
    }
    Ok(())
}

fn sorted_subdirs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| HxCoreError::io_path(dir, e))? {
        let entry = entry.map_err(|e| HxCoreError::io_path(dir, e))?;
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}
