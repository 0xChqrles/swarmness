//! Public-list watcher (M2-08 / M2-T05): mirrors the public list and public trees via
//! the pack's `official read` / `official read --tree`, respects call rate limits,
//! survives unreachable servers without losing state, stores `public.seen`, `bar.read`,
//! and `public.copied` in the ledger (treating rival text strictly as data), and
//! automatically files `open` `lift` questions for new public items with a stated mechanism.

use crate::alerts::{AlertCode, AlertDispatcher, AlertSink};
use crate::bench::{BenchService, OfficialItem, OfficialReadOutput};
use crate::common::{atomic_write_json, BenchError, Result};
use chrono::{DateTime, Utc};
use hx_core::{goal_for_new_question, Ledger};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Default bounded timeout for `./official read` subprocess calls (60 seconds).
pub const DEFAULT_OFFICIAL_READ_TIMEOUT: StdDuration = StdDuration::from_secs(60);

/// Maximum bytes read from stdout/stderr of `./official read` (16 MiB).
const MAX_OFFICIAL_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;

/// Abstraction over the pack's `official` executable so the watcher works with both
/// `BenchService` (real/toy packs) and fault-injected mock clients in tests.
pub trait OfficialClient {
    /// Invoke `./official read` live.
    fn read_list(&mut self) -> Result<OfficialReadOutput>;

    /// Invoke `./official read --tree <item_id> <out_dir>`.
    fn fetch_tree(&mut self, item_id: &str, out_dir: &Path) -> Result<()>;

    /// Configured minimum seconds between calls (`pack.official.min_seconds_between_calls`).
    fn min_seconds_between_calls(&self) -> u64;
}

/// Live `OfficialClient` backed directly by a `BenchService`.
pub struct BenchOfficialClient<'a> {
    bench: &'a mut BenchService,
    min_interval_s: u64,
    timeout: StdDuration,
}

impl<'a> BenchOfficialClient<'a> {
    pub fn new(bench: &'a mut BenchService) -> Self {
        let min_interval_s = bench.pack().official.min_seconds_between_calls.unwrap_or(0);
        Self {
            bench,
            min_interval_s,
            timeout: DEFAULT_OFFICIAL_READ_TIMEOUT,
        }
    }

    pub fn with_min_interval(mut self, seconds: u64) -> Self {
        self.min_interval_s = seconds;
        self
    }

    pub fn with_timeout(mut self, timeout: StdDuration) -> Self {
        self.timeout = timeout.max(StdDuration::from_millis(50));
        self
    }

    pub fn bench_mut(&mut self) -> &mut BenchService {
        self.bench
    }
}

impl OfficialClient for BenchOfficialClient<'_> {
    fn read_list(&mut self) -> Result<OfficialReadOutput> {
        let scratch = crate::common::ScratchDir::new("watcher-official-read")?;
        let env = crate::common::build_step_env(
            &crate::common::default_safe_path(),
            scratch.path(),
            &self.bench.core_pack().dir,
            None,
        )?;
        let exe = self.bench.core_pack().official_path.clone();
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("read")
            .current_dir(scratch.path())
            .env_clear()
            .envs(&env)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn()?;
        let child_pid = child.id();

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_handle = std::thread::spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            if let Some(p) = stdout_pipe {
                let _ = p.take(MAX_OFFICIAL_OUTPUT_BYTES).read_to_end(&mut buf);
            }
            buf
        });
        let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            if let Some(p) = stderr_pipe {
                let _ = p.take(MAX_OFFICIAL_OUTPUT_BYTES).read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait()? {
                Some(st) => break st,
                None => {
                    if Instant::now() >= deadline {
                        #[cfg(unix)]
                        let _ = hx_adapters::adapter::stop_process_group(
                            child_pid,
                            StdDuration::from_millis(200),
                        );
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = stdout_handle.join();
                        let _ = stderr_handle.join();
                        return Err(BenchError::EvaluatorUnavailable(format!(
                            "official read timed out after {}ms",
                            self.timeout.as_millis()
                        )));
                    }
                    std::thread::sleep(StdDuration::from_millis(10));
                }
            }
        };

        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        if !status.success() {
            return Err(BenchError::EvaluatorUnavailable(format!(
                "official read failed (status {:?}): {}",
                status.code(),
                String::from_utf8_lossy(&stderr)
            )));
        }
        let parsed: OfficialReadOutput = serde_json::from_slice(&stdout).map_err(|e| {
            BenchError::PackContract(format!(
                "invalid official read JSON: {e}; stdout={}",
                String::from_utf8_lossy(&stdout)
            ))
        })?;
        if parsed.v != 1 {
            return Err(BenchError::PackContract(format!(
                "unsupported official read version {}",
                parsed.v
            )));
        }
        Ok(parsed)
    }

    fn fetch_tree(&mut self, item_id: &str, out_dir: &Path) -> Result<()> {
        self.bench.fetch_official_tree(item_id, out_dir)
    }

    fn min_seconds_between_calls(&self) -> u64 {
        self.min_interval_s
    }
}

/// One bar reading recorded in watcher history (`08-privacy-and-release.md` §11).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BarHistoryEntry {
    pub at: DateTime<Utc>,
    pub bar: f64,
    pub step: f64,
    pub in_flight: Option<u64>,
}

/// One recorded copy of a released piece of ours by another team (`02-data-model.md` §5.8).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CopyObservation {
    pub piece: String,
    pub item: String,
    pub first_seen: String,
    pub minutes: Option<f64>,
}

/// Persisted watcher state under `$HX_HOME/watcher_state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatcherState {
    pub last_call_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub total_polls: u64,
    pub last_bar: Option<f64>,
    pub last_step: Option<f64>,
    pub bar_history: Vec<BarHistoryEntry>,
    /// Mapping from tree hash -> mirrored directory path (relative to `$HX_HOME/public_trees/`).
    pub mirrored_trees: BTreeMap<String, String>,
    /// Set of `(piece_id, public_item_id)` pairs already emitted as `public.copied`.
    pub recorded_copies: BTreeSet<(String, String)>,
}

/// Summary of a newly discovered public item during a watcher poll.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPublicItem {
    pub item_id: String,
    pub official_id: String,
    pub tree: String,
    pub parent: Option<String>,
    pub lineage: Option<String>,
    pub has_mechanism: bool,
    pub note_blob: Option<String>,
    pub mirrored_dir: Option<PathBuf>,
    pub lift_question_id: Option<String>,
    pub mean_score: Option<f64>,
    pub discovered_at: DateTime<Utc>,
    pub detection_delay_s: Option<f64>,
}

/// Outcome of one watcher poll round.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PollOutcome {
    /// Pack has no official evaluator (`{"v": 1, "none": true}`).
    NoOfficialEvaluator,
    /// Skipped to respect `official.min_seconds_between_calls`.
    RateLimited {
        retry_after_s: i64,
        last_call_at: DateTime<Utc>,
    },
    /// Official server unreachable or returned an error; state preserved for retry.
    Unreachable {
        error: String,
        consecutive_failures: u32,
    },
    /// Poll succeeded and synced the public list, trees, lifts, bar, and copy tracking.
    Synced {
        polled_at: DateTime<Utc>,
        bar: Option<f64>,
        step: Option<f64>,
        in_flight: Option<u64>,
        new_items: Vec<DiscoveredPublicItem>,
        updated_items: Vec<String>,
        lifts_filed: Vec<String>,
        copies_detected: Vec<CopyObservation>,
    },
}

/// Aggregated statistics maintained by the watcher for the release controller (`08-privacy-and-release.md` §11).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatcherStats {
    pub total_public_items: usize,
    pub items_with_mechanism: usize,
    pub bar_changes: usize,
    pub copy_delays_minutes: Vec<f64>,
    pub median_copy_delay_minutes: Option<f64>,
    pub field_runs_last_2h: usize,
    pub field_rate_per_hour: f64,
}

/// Public-list watcher mirroring official items, trees, bar readings, copy tracking,
/// and automatic `lift` filing (M2-08 / M2-T05).
pub struct PublicWatcher {
    home_dir: PathBuf,
    state: WatcherState,
}

impl PublicWatcher {
    /// Open or initialize the watcher under `$HX_HOME`.
    pub fn open(home_dir: impl Into<PathBuf>) -> Result<Self> {
        let home_dir = home_dir.into();
        fs::create_dir_all(home_dir.join("public_trees"))?;
        let state_path = home_dir.join("watcher_state.json");
        let state = if state_path.exists() {
            fs::read_to_string(&state_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<WatcherState>(&raw).ok())
                .unwrap_or_default()
        } else {
            WatcherState::default()
        };
        Ok(Self { home_dir, state })
    }

    pub fn state(&self) -> &WatcherState {
        &self.state
    }

    pub fn public_trees_dir(&self) -> PathBuf {
        self.home_dir.join("public_trees")
    }

    /// Returns the mirrored directory path for `tree_hash`, if mirrored.
    pub fn mirrored_tree_path(&self, tree_hash: &str) -> Option<PathBuf> {
        self.state
            .mirrored_trees
            .get(tree_hash)
            .map(|rel| self.public_trees_dir().join(rel))
            .filter(|p| p.is_dir())
    }

    fn state_path(&self) -> PathBuf {
        self.home_dir.join("watcher_state.json")
    }

    fn persist(&self) -> Result<()> {
        atomic_write_json(&self.state_path(), &self.state)
    }

    /// Run one watcher polling round at `now`, respecting `min_seconds_between_calls`
    /// and surviving unreachable servers without losing state.
    pub fn poll(
        &mut self,
        client: &mut dyn OfficialClient,
        ledger: &mut Ledger,
        now: DateTime<Utc>,
    ) -> Result<PollOutcome> {
        self.poll_with_alerts::<crate::alerts::MemoryAlertSink>(client, ledger, now, None)
    }

    /// Run one watcher polling round at `now`, optionally delivering `AlertCode::BarMoved`
    /// through `alerts` when the official bar or step changes from a previously observed reading.
    pub fn poll_with_alerts<S: AlertSink>(
        &mut self,
        client: &mut dyn OfficialClient,
        ledger: &mut Ledger,
        now: DateTime<Utc>,
        alerts: Option<&mut AlertDispatcher<S>>,
    ) -> Result<PollOutcome> {
        let min_interval = client.min_seconds_between_calls() as i64;
        if min_interval > 0 {
            if let Some(last) = self.state.last_call_at {
                let elapsed = (now - last).num_seconds();
                // Handle backward clock jumps (`elapsed < 0`) by proceeding instead of freezing.
                if elapsed >= 0 && elapsed < min_interval {
                    return Ok(PollOutcome::RateLimited {
                        retry_after_s: min_interval - elapsed,
                        last_call_at: last,
                    });
                }
            }
        }

        self.state.last_call_at = Some(now);
        self.state.total_polls += 1;

        let output = match client.read_list() {
            Ok(out) => out,
            Err(err) => {
                self.state.consecutive_failures += 1;
                let msg = err.to_string();
                self.state.last_error = Some(msg.clone());
                self.persist()?;
                return Ok(PollOutcome::Unreachable {
                    error: msg,
                    consecutive_failures: self.state.consecutive_failures,
                });
            }
        };

        self.state.consecutive_failures = 0;
        self.state.last_error = None;
        self.state.last_success_at = Some(now);

        if output.none {
            self.persist()?;
            return Ok(PollOutcome::NoOfficialEvaluator);
        }

        // 1. Record live `bar.read` and update bar history.
        if let (Some(bar), Some(step)) = (output.bar, output.step) {
            let mut bar_ev = json!({
                "bar": bar,
                "step": step,
            });
            if let Some(in_flight) = output.in_flight {
                bar_ev["in_flight"] = json!(in_flight);
            }
            ledger.append("bar.read", "watcher", bar_ev)?;

            let had_prev_bar = self.state.last_bar.is_some() || self.state.last_step.is_some();
            let bar_changed =
                self.state.last_bar != Some(bar) || self.state.last_step != Some(step);
            if bar_changed || self.state.bar_history.is_empty() {
                self.state.bar_history.push(BarHistoryEntry {
                    at: now,
                    bar,
                    step,
                    in_flight: output.in_flight,
                });
            }
            self.state.last_bar = Some(bar);
            self.state.last_step = Some(step);

            if had_prev_bar && bar_changed {
                if let Some(dispatcher) = alerts {
                    // Resolve prior BarMoved so each distinct bar move alerts once.
                    dispatcher.resolve(AlertCode::BarMoved, None);
                    dispatcher.emit(AlertCode::BarMoved, None, now, Some(ledger))?;
                } else {
                    ledger.append(
                        "alert.sent",
                        "watcher",
                        json!({
                            "code": AlertCode::BarMoved.as_str(),
                            "text": AlertCode::BarMoved.fixed_text(),
                            "delivered": false,
                        }),
                    )?;
                }
            }
        }

        // 2. Group official runs by `tree` hash (`public_item` has UNIQUE(tree)).
        let mut grouped: BTreeMap<String, Vec<&OfficialItem>> = BTreeMap::new();
        for item in &output.items {
            if item.tree.trim().is_empty() {
                continue;
            }
            grouped.entry(item.tree.clone()).or_default().push(item);
        }

        // Lift questions are strictly `open` and must reference only the latest `open` public base,
        // never a `private` champion stack (`05-work-lifecycle.md` §8.5, `08-privacy-and-release.md` §3).
        let public_base = latest_open_base_id(ledger)?;
        let mut new_items = Vec::new();
        let mut updated_items = Vec::new();
        let mut lifts_filed = Vec::new();
        let mut copies_detected = Vec::new();

        // Build lookup of known lineages by tree hash from ledger so child items inherit lineage.
        let mut known_lineages = load_known_lineages(ledger)?;

        for (tree_hash, runs) in grouped {
            let primary = runs[0];
            let existing = find_public_item_by_tree(ledger, &tree_hash)?;

            // Collect all official scores with their conditions.
            let scores_json = build_scores_json(&runs);
            let mean_score = compute_mean_score(&runs);

            // Rival text is strictly stored as data in the content-addressed blob store, never instructions.
            let mechanism_text = runs
                .iter()
                .filter_map(|r| r.mechanism.as_deref())
                .map(str::trim)
                .find(|s| !s.is_empty());

            let parent = runs.iter().find_map(|r| r.parent.clone());
            let is_ours = runs.iter().any(|r| r.ours.unwrap_or(false));

            let first_seen = runs
                .iter()
                .filter_map(|r| r.filed_at.as_deref())
                .min()
                .map(|s| s.to_string())
                .unwrap_or_else(|| now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());

            let pieces_list: Vec<String> = mechanism_text
                .map(|m| vec![truncate_label(m, 120)])
                .unwrap_or_default();

            match existing {
                None => {
                    // New public tree: mirror it via `./official read --tree <id> <dir>`.
                    let tree_rel = sanitize_tree_dir_name(&tree_hash);
                    let target_dir = self.public_trees_dir().join(&tree_rel);
                    let mirrored_dir = if target_dir.is_dir() {
                        self.state
                            .mirrored_trees
                            .insert(tree_hash.clone(), tree_rel);
                        Some(target_dir)
                    } else {
                        match client.fetch_tree(&primary.id, &target_dir) {
                            Ok(()) => {
                                self.state
                                    .mirrored_trees
                                    .insert(tree_hash.clone(), tree_rel);
                                Some(target_dir)
                            }
                            Err(_) => {
                                // Best-effort mirror: don't lose the public item if tree fetch fails transiently.
                                None
                            }
                        }
                    };

                    // Determine lineage: inherit from parent if known, or inspect mirrored metadata / default "main".
                    let lineage = parent
                        .as_deref()
                        .and_then(|p| known_lineages.get(p).cloned())
                        .or_else(|| mirrored_dir.as_deref().and_then(read_optional_lineage_hint))
                        .or_else(|| Some("main".to_string()));
                    if let Some(ref lin) = lineage {
                        known_lineages.insert(tree_hash.clone(), lin.clone());
                    }

                    // Store rival's stated mechanism strictly as a data blob (`note`).
                    let note_blob = match mechanism_text {
                        Some(text) => Some(ledger.store_blob(text.as_bytes())?),
                        None => None,
                    };

                    let item_id = ledger.next_id("u")?;
                    let mut seen_ev = json!({
                        "id": item_id,
                        "tree": tree_hash,
                        "first_seen": first_seen,
                        "scores": scores_json,
                        "pieces": pieces_list,
                    });
                    if let Some(ref lin) = lineage {
                        seen_ev["lineage"] = json!(lin);
                    }
                    if let Some(ref p) = parent {
                        seen_ev["parent"] = json!(p);
                    }
                    if let Some(ref nb) = note_blob {
                        seen_ev["note"] = json!(nb);
                    }
                    ledger.append("public.seen", "watcher", seen_ev)?;

                    // Automatically file an `open` `lift` question ONLY for new non-ours items
                    // with a stated mechanism, passing duplicate/closure admission (05 §2.3 & §2.6, M2-T05).
                    let lift_question_id = if !is_ours && mechanism_text.is_some() {
                        file_lift_question_if_admitted(
                            ledger,
                            &item_id,
                            &primary.id,
                            &tree_hash,
                            public_base.as_deref(),
                        )?
                    } else {
                        None
                    };
                    if let Some(ref qid) = lift_question_id {
                        lifts_filed.push(qid.clone());
                    }

                    // Track copies of our released pieces in rival trees (`public.copied`).
                    if !is_ours {
                        let detected = detect_and_record_copies(
                            ledger,
                            &mut self.state.recorded_copies,
                            &item_id,
                            &first_seen,
                            mechanism_text,
                            mirrored_dir.as_deref(),
                        )?;
                        copies_detected.extend(detected);
                    }

                    let detection_delay_s = DateTime::parse_from_rfc3339(&first_seen)
                        .ok()
                        .map(|t| (now - t.with_timezone(&Utc)).num_milliseconds() as f64 / 1000.0);

                    new_items.push(DiscoveredPublicItem {
                        item_id,
                        official_id: primary.id.clone(),
                        tree: tree_hash,
                        parent,
                        lineage,
                        has_mechanism: mechanism_text.is_some(),
                        note_blob,
                        mirrored_dir,
                        lift_question_id,
                        mean_score,
                        discovered_at: now,
                        detection_delay_s,
                    });
                }
                Some(existing_row) => {
                    // Existing tree: update `public.seen` if scores changed (e.g. queued -> scored,
                    // or additional official runs arrived for the same tree).
                    let new_scores_canonical = hx_core::to_canonical_json(&scores_json)?;
                    if new_scores_canonical != existing_row.scores_json {
                        let mut seen_ev = json!({
                            "id": existing_row.id,
                            "tree": tree_hash,
                            "first_seen": existing_row.first_seen,
                            "scores": scores_json,
                            "pieces": pieces_list,
                        });
                        if let Some(ref lin) = existing_row.lineage {
                            seen_ev["lineage"] = json!(lin);
                        }
                        if let Some(ref p) = parent.or(existing_row.parent.clone()) {
                            seen_ev["parent"] = json!(p);
                        }
                        if let Some(ref nb) = existing_row.note_hash {
                            seen_ev["note"] = json!(nb);
                        }
                        ledger.append("public.seen", "watcher", seen_ev)?;
                        updated_items.push(existing_row.id.clone());
                    }
                }
            }
        }

        self.persist()?;
        Ok(PollOutcome::Synced {
            polled_at: now,
            bar: output.bar,
            step: output.step,
            in_flight: output.in_flight,
            new_items,
            updated_items,
            lifts_filed,
            copies_detected,
        })
    }

    /// Compute summary statistics from the ledger and watcher history (`08-privacy-and-release.md` §11).
    pub fn compute_stats(&self, ledger: &Ledger, now: DateTime<Utc>) -> Result<WatcherStats> {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT scores, note_hash, first_copy FROM public_item")
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let mut total_public_items = 0usize;
        let mut items_with_mechanism = 0usize;
        let mut copy_delays = Vec::new();
        let mut field_runs_last_2h = 0usize;
        let two_hours_ago = now - chrono::Duration::hours(2);

        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        for row in rows {
            let (scores_str, note_hash, first_copy) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            total_public_items += 1;
            if note_hash.is_some() {
                items_with_mechanism += 1;
            }
            if let Some(fc_str) = first_copy {
                if let Ok(fc_val) = serde_json::from_str::<Value>(&fc_str) {
                    if let Some(mins) = fc_val.get("minutes").and_then(Value::as_f64) {
                        copy_delays.push(mins);
                    }
                }
            }
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&scores_str) {
                for entry in arr {
                    let ours = entry.get("ours").and_then(Value::as_bool).unwrap_or(false);
                    if ours {
                        continue;
                    }
                    if let Some(ts_str) = entry
                        .get("filed_at")
                        .or_else(|| entry.get("at"))
                        .and_then(Value::as_str)
                    {
                        if let Ok(ts) = DateTime::parse_from_rfc3339(ts_str) {
                            let utc = ts.with_timezone(&Utc);
                            if utc >= two_hours_ago && utc <= now {
                                field_runs_last_2h += 1;
                            }
                        }
                    }
                }
            }
        }

        copy_delays.sort_by(|a, b| a.total_cmp(b));
        let median_copy_delay_minutes = if copy_delays.is_empty() {
            None
        } else {
            let mid = copy_delays.len() / 2;
            if copy_delays.len() % 2 == 1 {
                Some(copy_delays[mid])
            } else {
                Some((copy_delays[mid - 1] + copy_delays[mid]) / 2.0)
            }
        };

        Ok(WatcherStats {
            total_public_items,
            items_with_mechanism,
            bar_changes: self.state.bar_history.len(),
            copy_delays_minutes: copy_delays,
            median_copy_delay_minutes,
            field_runs_last_2h,
            field_rate_per_hour: field_runs_last_2h as f64 / 2.0,
        })
    }
}

struct ExistingPublicItem {
    id: String,
    lineage: Option<String>,
    parent: Option<String>,
    first_seen: String,
    scores_json: String,
    note_hash: Option<String>,
}

fn latest_open_base_id(ledger: &Ledger) -> Result<Option<String>> {
    ledger
        .connection()
        .query_row(
            "SELECT id FROM base WHERE class = 'open' ORDER BY since DESC, id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

fn find_public_item_by_tree(
    ledger: &Ledger,
    tree_hash: &str,
) -> Result<Option<ExistingPublicItem>> {
    ledger
        .connection()
        .query_row(
            "SELECT id, lineage, parent, first_seen, scores, note_hash \
             FROM public_item WHERE tree = ?1 LIMIT 1",
            [tree_hash],
            |r| {
                Ok(ExistingPublicItem {
                    id: r.get(0)?,
                    lineage: r.get(1)?,
                    parent: r.get(2)?,
                    first_seen: r.get(3)?,
                    scores_json: r.get(4)?,
                    note_hash: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

fn load_known_lineages(ledger: &Ledger) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    let mut stmt = ledger
        .connection()
        .prepare("SELECT tree, lineage FROM public_item WHERE lineage IS NOT NULL")
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        let (tree, lin) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        map.insert(tree, lin);
    }
    Ok(map)
}

fn build_scores_json(runs: &[&OfficialItem]) -> Value {
    let mut entries = Vec::with_capacity(runs.len());
    for run in runs {
        let mut obj = json!({
            "official_id": run.id,
            "state": run.state.as_deref().unwrap_or("unknown"),
            "ours": run.ours.unwrap_or(false),
        });
        if let Some(score) = run.score {
            obj["score"] = json!(score);
        }
        if let Some(ref at) = run.scored_at {
            obj["at"] = json!(at);
        }
        if let Some(ref filed) = run.filed_at {
            obj["filed_at"] = json!(filed);
        }
        if let Some(ref cond) = run.conditions {
            obj["conditions"] = cond.clone();
        }
        entries.push(obj);
    }
    Value::Array(entries)
}

fn compute_mean_score(runs: &[&OfficialItem]) -> Option<f64> {
    let scores: Vec<f64> = runs.iter().filter_map(|r| r.score).collect();
    if scores.is_empty() {
        None
    } else {
        Some(scores.iter().sum::<f64>() / scores.len() as f64)
    }
}

/// File an `open` `lift` question (`origin = "watcher"`) if it passes the duplicate & closure
/// admission check (`05-work-lifecycle.md` §2.3 & §2.6, M2-T05).
///
/// The statement never interpolates rival free-text directly as instructions; rival text
/// lives solely in the `public_item.note_hash` data blob.
pub fn file_lift_question_if_admitted(
    ledger: &mut Ledger,
    public_item_id: &str,
    official_id: &str,
    tree_hash: &str,
    current_base: Option<&str>,
) -> Result<Option<String>> {
    let pool = format!("public:{tree_hash}");

    // 1. Duplicate check: existing lift question for same public item or same tree hash.
    let dup: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT id FROM question \
             WHERE kind = 'lift' \
               AND (pool = ?1 OR sources LIKE ?2) \
             LIMIT 1",
            params![pool, format!("%\"{public_item_id}\"%")],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    if dup.is_some() {
        return Ok(None);
    }

    // 2. Closure check: active closure on current base covering this exact item ID or tree hash.
    //    Uses token-boundary matching so `u1` never falsely collides with `u10`.
    let closed_match = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, COALESCE(form, ''), COALESCE(scope, '') FROM claim \
                 WHERE kind = 'closure' AND withdrawn = 0 AND reopened_by IS NULL \
                   AND (?1 IS NULL OR base IS NULL OR base = ?1)",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows: Vec<(String, String, String)> = stmt
            .query_map([current_base], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        rows.into_iter().find(|(_, form, scope)| {
            contains_token(form, public_item_id)
                || contains_token(scope, public_item_id)
                || contains_token(form, tree_hash)
                || contains_token(scope, tree_hash)
        })
    };
    if closed_match.is_some() {
        return Ok(None);
    }

    let qid = ledger.next_id("q")?;
    let statement = format!(
        "Port published mechanism from public item {public_item_id} ({official_id}) onto public base behind its own switch"
    );
    let mut ev = json!({
        "id": qid,
        "kind": "lift",
        "statement": statement,
        "pool": pool,
        "class": "open",
        "origin": "watcher",
        "card_allowance": 3,
        "state": "open",
        "sources": [public_item_id],
    });
    if let Some(base_id) = current_base {
        ev["base"] = json!(base_id);
    }
    if let Some(goal) = goal_for_new_question(ledger, None)? {
        ev["goal"] = json!(goal);
    }
    ledger.append("question.created", "watcher", ev)?;
    Ok(Some(qid))
}

/// Detect whether a rival public item carries any of our `released` pieces, recording
/// `public.copied` with elapsed minutes since release (`02-data-model.md` §5.8).
fn detect_and_record_copies(
    ledger: &mut Ledger,
    recorded_copies: &mut BTreeSet<(String, String)>,
    item_id: &str,
    item_first_seen: &str,
    mechanism_text: Option<&str>,
    mirrored_dir: Option<&Path>,
) -> Result<Vec<CopyObservation>> {
    let released: Vec<(String, String, String)> = {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id, switch, changed_at FROM piece WHERE state = 'released'")
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        rows
    };

    if released.is_empty() {
        return Ok(Vec::new());
    }

    // Collect searchable plain text from rival's stated mechanism + mirrored text files (data only).
    let mut haystack = String::new();
    if let Some(m) = mechanism_text {
        haystack.push_str(m);
        haystack.push('\n');
    }
    if let Some(dir) = mirrored_dir {
        collect_small_text_files(dir, &mut haystack, 64 * 1024);
    }
    let haystack_lower = haystack.to_ascii_lowercase();
    let seen_ts = DateTime::parse_from_rfc3339(item_first_seen)
        .ok()
        .map(|t| t.with_timezone(&Utc));

    let mut detected = Vec::new();
    for (piece_id, switch, released_at) in released {
        if switch.trim().is_empty() {
            continue;
        }
        let key = (piece_id.clone(), item_id.to_string());
        if recorded_copies.contains(&key) {
            continue;
        }
        let sw_lower = switch.to_ascii_lowercase();
        let matched = contains_token(&haystack_lower, &sw_lower);
        if !matched {
            continue;
        }

        let minutes = match (
            seen_ts,
            DateTime::parse_from_rfc3339(&released_at)
                .ok()
                .map(|t| t.with_timezone(&Utc)),
        ) {
            (Some(s), Some(r)) => Some(((s - r).num_seconds() as f64 / 60.0).max(0.0)),
            _ => None,
        };

        let mut ev = json!({
            "piece": piece_id,
            "item": item_id,
            "first_seen": item_first_seen,
        });
        if let Some(mins) = minutes {
            ev["minutes"] = json!(mins);
        }
        ledger.append("public.copied", "watcher", ev)?;
        recorded_copies.insert(key);
        detected.push(CopyObservation {
            piece: piece_id,
            item: item_id.to_string(),
            first_seen: item_first_seen.to_string(),
            minutes,
        });
    }

    Ok(detected)
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut idx = max_bytes.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn contains_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0usize;
    while start < haystack.len() {
        let Some(pos) = haystack[start..].find(needle) else {
            break;
        };
        let abs = start + pos;
        let before_ok = abs == 0 || !is_word_byte(bytes[abs - 1]);
        let after_idx = abs + nlen;
        let after_ok = after_idx >= bytes.len() || !is_word_byte(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

fn collect_small_text_files(dir: &Path, out: &mut String, budget: usize) {
    if out.len() >= budget {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= budget {
            break;
        }
        if path.is_dir() {
            collect_small_text_files(&path, out, budget);
        } else if path.is_file() {
            if let Ok(meta) = fs::metadata(&path) {
                if meta.len() <= 32 * 1024 {
                    if let Ok(text) = fs::read_to_string(&path) {
                        let remaining = budget.saturating_sub(out.len());
                        if text.len() <= remaining {
                            out.push_str(&text);
                        } else {
                            let cut = floor_char_boundary(&text, remaining);
                            out.push_str(&text[..cut]);
                        }
                        out.push('\n');
                    }
                }
            }
        }
    }
}

fn read_optional_lineage_hint(tree_dir: &Path) -> Option<String> {
    // Generic metadata lookup: if the mirrored tree carries a plain `lineage = "..."` file hint
    // in a small top-level or immediate child manifest, read it as data without branching on pack names.
    let mut buf = String::new();
    collect_small_text_files(tree_dir, &mut buf, 16 * 1024);
    for line in buf.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("lineage") {
            let rest = rest.trim();
            if let Some(rhs) = rest.strip_prefix('=') {
                let val = rhs.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty()
                    && val
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn sanitize_tree_dir_name(tree_hash: &str) -> String {
    let cleaned: String = tree_hash
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let suffix = &hx_core::sha256_hex(tree_hash.as_bytes())[..12];
    if cleaned.is_empty() {
        format!("tree-{suffix}")
    } else {
        format!("{cleaned}-{suffix}")
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let single_line = s.replace(['\r', '\n'], " ");
    let trimmed = single_line.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
