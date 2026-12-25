//! Local mock official server / backend wrapping `packs/toy/official` with
//! deterministic test switches (`drop_reply`, `refuse`, `delay`, `change_bar`,
//! `change_step`, `in_flight` limit, call-rate limit) and exact call/submission
//! counters (`docs/spec/03-pack-interface.md` §5.4, M3-05, M3-T02, M3-T04).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::compute_artifact_hash;

use crate::error::{ReleaseError, Result};

/// One item in the public submission list returned by `official read`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OfficialListItem {
    pub id: String,
    pub tree: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub filed_at: String,
    pub state: String,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub scored_at: Option<String>,
    #[serde(default)]
    pub ours: bool,
    #[serde(default)]
    pub mechanism: Option<String>,
    #[serde(default)]
    pub conditions: BTreeMap<String, Value>,
}

/// Answer of `official read` (`docs/spec/03-pack-interface.md` §5.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OfficialReadResponse {
    pub bar: f64,
    pub step: f64,
    pub in_flight: u32,
    pub queue: u32,
    pub items: Vec<OfficialListItem>,
}

/// Answer of `official submit` (`docs/spec/03-pack-interface.md` §5.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OfficialSubmitResponse {
    Accepted { id: String },
    Refused { reason: String },
    Unknown,
}

/// Answer of `official wait` (`docs/spec/03-pack-interface.md` §5.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OfficialWaitResponse {
    pub id: String,
    pub state: String,
    pub score: Option<f64>,
    pub promoted: bool,
    #[serde(default)]
    pub conditions: BTreeMap<String, Value>,
}

/// Exact call and submission counters tracked by the mock official server (M3-05).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockServerStats {
    pub read_calls: usize,
    pub submit_calls: usize,
    pub wait_calls: usize,
    pub total_calls: usize,
    pub accepted_submissions: usize,
    pub refused_submissions: usize,
    pub dropped_reply_submissions: usize,
    pub call_timestamps: Vec<DateTime<Utc>>,
}

impl MockServerStats {
    /// Returns the maximum number of server calls falling within any sliding
    /// window of `window_secs` seconds (inclusive of endpoints). Used by M3-T02e.
    pub fn max_calls_in_window(&self, window_secs: u64) -> usize {
        if self.call_timestamps.is_empty() {
            return 0;
        }
        let mut ts = self.call_timestamps.clone();
        ts.sort();
        let window = Duration::seconds(window_secs as i64);
        let mut best = 0usize;
        let mut left = 0usize;
        for right in 0..ts.len() {
            while ts[right] - ts[left] > window {
                left += 1;
            }
            best = best.max(right - left + 1);
        }
        best
    }
}

/// Fault-injection and limit switches for the mock official server (M3-05).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MockServerSwitches {
    pub bar: f64,
    pub step: f64,
    pub drop_reply: bool,
    pub refuse_reason: Option<String>,
    pub delay_s: f64,
    pub max_in_flight: u32,
    pub min_seconds_between_calls: u64,
    /// Optional sliding-window rate limit `(max_calls, window_secs)`.
    pub window_rate_limit: Option<(usize, u64)>,
}

impl Default for MockServerSwitches {
    fn default() -> Self {
        Self {
            bar: 1501.5,
            step: 0.5,
            drop_reply: false,
            refuse_reason: None,
            delay_s: 0.0,
            max_in_flight: 1,
            min_seconds_between_calls: 0,
            window_rate_limit: None,
        }
    }
}

/// Abstract official backend shared by the in-memory mock server and the
/// subprocess `packs/toy/official` wrapper.
pub trait OfficialBackend {
    fn read(&mut self, now: DateTime<Utc>) -> Result<OfficialReadResponse>;
    fn submit(
        &mut self,
        tree_dir: &Path,
        notes_file: &Path,
        now: DateTime<Utc>,
    ) -> Result<OfficialSubmitResponse>;
    fn wait(
        &mut self,
        official_id: &str,
        timeout_s: f64,
        now: DateTime<Utc>,
    ) -> Result<OfficialWaitResponse>;
    fn stats(&self) -> MockServerStats;
    fn switches(&self) -> &MockServerSwitches;
    fn switches_mut(&mut self) -> &mut MockServerSwitches;
}

// ---------------------------------------------------------------------------
// 1. Subprocess wrapper around `packs/toy/official`
// ---------------------------------------------------------------------------

/// Local mock official server that executes the real `packs/toy/official`
/// binary against an isolated pack copy + state directory, syncing `switches.json`
/// and tracking exact call and submission counts.
pub struct ToyPackOfficialServer {
    pack_copy_dir: PathBuf,
    official_bin: PathBuf,
    state_dir: PathBuf,
    switches: MockServerSwitches,
    stats: MockServerStats,
    credential_file: Option<PathBuf>,
}

impl ToyPackOfficialServer {
    /// Creates an isolated working copy of `toy_pack_dir` inside `work_root`
    /// with `noise.toml` pointed at `work_root/official_state`.
    pub fn from_toy_pack(toy_pack_dir: &Path, work_root: &Path) -> Result<Self> {
        let pack_copy_dir = work_root.join("toy_pack");
        let state_dir = work_root.join("official_state");
        fs::create_dir_all(&pack_copy_dir)?;
        fs::create_dir_all(&state_dir)?;

        copy_dir_recursive(toy_pack_dir, &pack_copy_dir)?;

        // Point `official_state` in the copied `noise.toml` to `state_dir`.
        let noise_path = pack_copy_dir.join("noise.toml");
        let noise_text = fs::read_to_string(&noise_path)?;
        let updated = replace_noise_official_state(&noise_text, &state_dir);
        fs::write(&noise_path, updated)?;

        // Read initial bar/step from `public/list.json`.
        let list_path = pack_copy_dir.join("public").join("list.json");
        let list_val: Value = serde_json::from_str(&fs::read_to_string(&list_path)?)?;
        let bar = list_val
            .get("bar")
            .and_then(Value::as_f64)
            .unwrap_or(1501.5);
        let step = list_val.get("step").and_then(Value::as_f64).unwrap_or(0.5);

        let switches = MockServerSwitches {
            bar,
            step,
            ..MockServerSwitches::default()
        };

        let official_bin = pack_copy_dir.join("official");
        let server = Self {
            pack_copy_dir,
            official_bin,
            state_dir,
            switches,
            stats: MockServerStats::default(),
            credential_file: None,
        };
        server.sync_switches_file()?;
        Ok(server)
    }

    /// Sets the optional credential file passed via `HX_CREDENTIAL_FILE` on `submit` only.
    pub fn set_credential_file(&mut self, path: PathBuf) {
        self.credential_file = Some(path);
    }

    pub fn set_bar(&mut self, bar: f64) -> Result<()> {
        self.switches.bar = bar;
        self.sync_switches_file()
    }

    pub fn set_step(&mut self, step: f64) -> Result<()> {
        self.switches.step = step;
        self.sync_switches_file()
    }

    pub fn set_drop_reply(&mut self, drop_reply: bool) -> Result<()> {
        self.switches.drop_reply = drop_reply;
        self.sync_switches_file()
    }

    pub fn set_refuse(&mut self, reason: Option<String>) -> Result<()> {
        self.switches.refuse_reason = reason;
        self.sync_switches_file()
    }

    pub fn set_delay_s(&mut self, delay_s: f64) -> Result<()> {
        self.switches.delay_s = delay_s;
        self.sync_switches_file()
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Reads the raw call counts persisted by `packs/toy/official` in `state.json`.
    pub fn toy_state_call_counts(&self) -> Result<(usize, usize, usize)> {
        let p = self.state_dir.join("state.json");
        if !p.is_file() {
            return Ok((0, 0, 0));
        }
        let val: Value = serde_json::from_str(&fs::read_to_string(&p)?)?;
        let calls = val.get("calls").cloned().unwrap_or(Value::Null);
        let r = calls.get("read").and_then(Value::as_u64).unwrap_or(0) as usize;
        let s = calls.get("submit").and_then(Value::as_u64).unwrap_or(0) as usize;
        let w = calls.get("wait").and_then(Value::as_u64).unwrap_or(0) as usize;
        Ok((r, s, w))
    }

    fn sync_switches_file(&self) -> Result<()> {
        let payload = json!({
            "bar": self.switches.bar,
            "step": self.switches.step,
            "drop_reply": self.switches.drop_reply,
            "refuse_reason": self.switches.refuse_reason,
            "delay_s": self.switches.delay_s,
        });
        fs::write(
            self.state_dir.join("switches.json"),
            serde_json::to_string_pretty(&payload)?,
        )?;
        Ok(())
    }

    fn check_rate_limit(&self, now: DateTime<Utc>) -> Option<String> {
        check_rate_limit_common(&self.stats.call_timestamps, &self.switches, now)
    }

    fn record_call(&mut self, now: DateTime<Utc>) {
        self.stats.total_calls += 1;
        self.stats.call_timestamps.push(now);
    }

    /// Reads current in-flight count for our submissions directly from `public/list.json`
    /// and `state.json` without firing an uncounted `./official read` subprocess.
    fn current_in_flight_from_disk(&self) -> Result<u32> {
        let now_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mut in_flight = 0u32;

        let list_path = self.pack_copy_dir.join("public").join("list.json");
        if list_path.is_file() {
            let list_val: Value = serde_json::from_str(&fs::read_to_string(&list_path)?)?;
            if let Some(items) = list_val.get("items").and_then(Value::as_array) {
                for it in items {
                    let ours = it.get("ours").and_then(Value::as_bool).unwrap_or(false);
                    let state = it.get("state").and_then(Value::as_str).unwrap_or("");
                    if ours && matches!(state, "queued" | "running") {
                        in_flight += 1;
                    }
                }
            }
        }

        let state_path = self.state_dir.join("state.json");
        if state_path.is_file() {
            let state_val: Value = serde_json::from_str(&fs::read_to_string(&state_path)?)?;
            if let Some(submitted) = state_val.get("submitted").and_then(Value::as_array) {
                for it in submitted {
                    let ours = it.get("ours").and_then(Value::as_bool).unwrap_or(false);
                    let state = it.get("state").and_then(Value::as_str).unwrap_or("");
                    let ready_at = it.get("ready_at").and_then(Value::as_f64).unwrap_or(0.0);
                    if ours && matches!(state, "queued" | "running") && now_epoch < ready_at {
                        in_flight += 1;
                    }
                }
            }
        }

        Ok(in_flight)
    }

    fn run_official(&self, args: &[&str], with_cred: bool) -> Result<(i32, Value)> {
        self.sync_switches_file()?;
        let mut cmd = Command::new(&self.official_bin);
        cmd.args(args)
            .env("HX_PACK_DIR", &self.pack_copy_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if with_cred {
            if let Some(ref cred) = self.credential_file {
                cmd.env("HX_CREDENTIAL_FILE", cred);
            }
        }
        let out = cmd.output()?;
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let val: Value = serde_json::from_str(stdout.trim()).map_err(|e| {
            ReleaseError::MockServer(format!(
                "invalid JSON from toy official (code={code}): {e}; stderr={}",
                String::from_utf8_lossy(&out.stderr)
            ))
        })?;
        Ok((code, val))
    }
}

impl OfficialBackend for ToyPackOfficialServer {
    fn read(&mut self, now: DateTime<Utc>) -> Result<OfficialReadResponse> {
        self.stats.read_calls += 1;
        self.record_call(now);
        let (code, val) = self.run_official(&["read"], false)?;
        if code != 0 {
            return Err(ReleaseError::MockServer(format!(
                "official read failed (code={code}): {val}"
            )));
        }
        let resp: OfficialReadResponse = serde_json::from_value(val)?;
        Ok(resp)
    }

    fn submit(
        &mut self,
        tree_dir: &Path,
        notes_file: &Path,
        now: DateTime<Utc>,
    ) -> Result<OfficialSubmitResponse> {
        // Check server-side rate limit and in-flight limit BEFORE calling `./official submit`.
        if let Some(reason) = self.check_rate_limit(now) {
            self.stats.submit_calls += 1;
            self.stats.refused_submissions += 1;
            self.record_call(now);
            return Ok(OfficialSubmitResponse::Refused { reason });
        }

        // Check in-flight count directly from state files without firing an uncounted `./official read`.
        let cur_in_flight = self.current_in_flight_from_disk()?;
        if cur_in_flight >= self.switches.max_in_flight {
            self.stats.submit_calls += 1;
            self.stats.refused_submissions += 1;
            self.record_call(now);
            return Ok(OfficialSubmitResponse::Refused {
                reason: "in_flight_limit".to_string(),
            });
        }

        self.stats.submit_calls += 1;
        self.record_call(now);

        let tree_s = tree_dir.to_string_lossy().into_owned();
        let notes_s = notes_file.to_string_lossy().into_owned();
        let (code, val) = self.run_official(&["submit", &tree_s, "--notes", &notes_s], true)?;
        let status = val.get("status").and_then(Value::as_str).unwrap_or("");

        match (code, status) {
            (0, "accepted") => {
                let id = val
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ReleaseError::MockServer("accepted response missing id".to_string())
                    })?
                    .to_string();
                self.stats.accepted_submissions += 1;
                Ok(OfficialSubmitResponse::Accepted { id })
            }
            (1, "refused") => {
                let reason = val
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("refused")
                    .to_string();
                self.stats.refused_submissions += 1;
                Ok(OfficialSubmitResponse::Refused { reason })
            }
            (4, "unknown") => {
                self.stats.accepted_submissions += 1;
                self.stats.dropped_reply_submissions += 1;
                Ok(OfficialSubmitResponse::Unknown)
            }
            _ => Err(ReleaseError::MockServer(format!(
                "unexpected official submit response (code={code}): {val}"
            ))),
        }
    }

    fn wait(
        &mut self,
        official_id: &str,
        timeout_s: f64,
        now: DateTime<Utc>,
    ) -> Result<OfficialWaitResponse> {
        self.stats.wait_calls += 1;
        self.record_call(now);
        let timeout_str = format!("{timeout_s}");
        let (code, val) =
            self.run_official(&["wait", official_id, "--timeout", &timeout_str], false)?;
        if code != 0 {
            return Err(ReleaseError::MockServer(format!(
                "official wait failed (code={code}): {val}"
            )));
        }
        let resp: OfficialWaitResponse = serde_json::from_value(val)?;
        Ok(resp)
    }

    fn stats(&self) -> MockServerStats {
        self.stats.clone()
    }

    fn switches(&self) -> &MockServerSwitches {
        &self.switches
    }

    fn switches_mut(&mut self) -> &mut MockServerSwitches {
        &mut self.switches
    }
}

// ---------------------------------------------------------------------------
// 2. Deterministic virtual-clock in-memory MockOfficialServer (M3-T02, M3-T04)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PendingEntry {
    item: OfficialListItem,
    ready_at: DateTime<Utc>,
    planned_score: f64,
}

/// Fast deterministic mock official server with virtual-clock advancement,
/// full switch support (`drop_reply`, `refuse`, `delay`, `change_bar`,
/// `change_step`, `in_flight` limit, call-rate limits), public-list injection,
/// and exact call/submission counters.
pub struct MockOfficialServer {
    switches: MockServerSwitches,
    items: Vec<OfficialListItem>,
    pending: Vec<PendingEntry>,
    next_id: u64,
    default_official_score: f64,
    stats: MockServerStats,
}

impl MockOfficialServer {
    /// Creates a fresh mock server with initial bar, step, and optional public items.
    pub fn new(bar: f64, step: f64, items: Vec<OfficialListItem>) -> Self {
        Self {
            switches: MockServerSwitches {
                bar,
                step,
                ..MockServerSwitches::default()
            },
            items,
            pending: Vec::new(),
            next_id: 201,
            default_official_score: bar + step + 1.0,
            stats: MockServerStats::default(),
        }
    }

    /// Loads initial public items, bar, and step from `packs/toy/public/list.json`.
    pub fn from_toy_public_list(list_json_path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(list_json_path)?;
        let resp: OfficialReadResponse = serde_json::from_str(&raw)?;
        Ok(Self::new(resp.bar, resp.step, resp.items))
    }

    pub fn set_bar(&mut self, bar: f64) {
        self.switches.bar = bar;
    }

    pub fn set_step(&mut self, step: f64) {
        self.switches.step = step;
    }

    pub fn set_drop_reply(&mut self, drop_reply: bool) {
        self.switches.drop_reply = drop_reply;
    }

    pub fn set_refuse(&mut self, reason: Option<String>) {
        self.switches.refuse_reason = reason;
    }

    pub fn set_delay_s(&mut self, delay_s: f64) {
        self.switches.delay_s = delay_s;
    }

    pub fn set_max_in_flight(&mut self, max_in_flight: u32) {
        self.switches.max_in_flight = max_in_flight;
    }

    pub fn set_min_seconds_between_calls(&mut self, secs: u64) {
        self.switches.min_seconds_between_calls = secs;
    }

    pub fn set_window_rate_limit(&mut self, limit: Option<(usize, u64)>) {
        self.switches.window_rate_limit = limit;
    }

    pub fn set_default_official_score(&mut self, score: f64) {
        self.default_official_score = score;
    }

    /// Injects an external public item (e.g. a rival run or copy during history replay).
    pub fn inject_item(&mut self, item: OfficialListItem) {
        if let Some(existing) = self.items.iter_mut().find(|i| i.id == item.id) {
            *existing = item;
        } else {
            self.items.push(item);
        }
    }

    /// Advances all pending items whose `ready_at <= now` to `scored`.
    pub fn advance(&mut self, now: DateTime<Utc>) {
        for p in &mut self.pending {
            if matches!(p.item.state.as_str(), "queued" | "running") && now >= p.ready_at {
                p.item.state = "scored".to_string();
                p.item.score = Some(p.planned_score);
                p.item.scored_at = Some(now.to_rfc3339());
            }
        }
    }

    fn all_items_snapshot(&self) -> Vec<OfficialListItem> {
        let mut all = self.items.clone();
        all.extend(self.pending.iter().map(|p| p.item.clone()));
        all
    }

    fn current_in_flight(&self) -> u32 {
        self.all_items_snapshot()
            .iter()
            .filter(|i| i.ours && matches!(i.state.as_str(), "queued" | "running"))
            .count() as u32
    }

    fn record_call(&mut self, now: DateTime<Utc>) {
        self.stats.total_calls += 1;
        self.stats.call_timestamps.push(now);
    }
}

impl OfficialBackend for MockOfficialServer {
    fn read(&mut self, now: DateTime<Utc>) -> Result<OfficialReadResponse> {
        self.advance(now);
        self.stats.read_calls += 1;
        self.record_call(now);
        let items = self.all_items_snapshot();
        let in_flight = items
            .iter()
            .filter(|i| i.ours && matches!(i.state.as_str(), "queued" | "running"))
            .count() as u32;
        let queue = items
            .iter()
            .filter(|i| matches!(i.state.as_str(), "queued" | "running"))
            .count() as u32;
        Ok(OfficialReadResponse {
            bar: self.switches.bar,
            step: self.switches.step,
            in_flight,
            queue,
            items,
        })
    }

    fn submit(
        &mut self,
        tree_dir: &Path,
        notes_file: &Path,
        now: DateTime<Utc>,
    ) -> Result<OfficialSubmitResponse> {
        self.advance(now);
        self.stats.submit_calls += 1;

        if let Some(reason) =
            check_rate_limit_common(&self.stats.call_timestamps, &self.switches, now)
        {
            self.record_call(now);
            self.stats.refused_submissions += 1;
            return Ok(OfficialSubmitResponse::Refused { reason });
        }
        self.record_call(now);

        if let Some(ref reason) = self.switches.refuse_reason {
            self.stats.refused_submissions += 1;
            return Ok(OfficialSubmitResponse::Refused {
                reason: reason.clone(),
            });
        }

        if self.current_in_flight() >= self.switches.max_in_flight {
            self.stats.refused_submissions += 1;
            return Ok(OfficialSubmitResponse::Refused {
                reason: "in_flight_limit".to_string(),
            });
        }

        if !tree_dir.is_dir() || !notes_file.is_file() {
            self.stats.refused_submissions += 1;
            return Ok(OfficialSubmitResponse::Refused {
                reason: "invalid_input".to_string(),
            });
        }

        let tree_hash = compute_artifact_hash(tree_dir)?;
        let mechanism = fs::read_to_string(notes_file)?
            .lines()
            .next()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let item_id = format!("o-{}", self.next_id);
        self.next_id += 1;

        let queue_before = self
            .all_items_snapshot()
            .iter()
            .filter(|i| matches!(i.state.as_str(), "queued" | "running"))
            .count();

        let mut conditions = BTreeMap::new();
        conditions.insert("queue_before".to_string(), json!(queue_before));

        let delay_ms = (self.switches.delay_s.max(0.0) * 1000.0) as i64;
        let ready_at = now + Duration::milliseconds(delay_ms);

        let entry = PendingEntry {
            item: OfficialListItem {
                id: item_id.clone(),
                tree: tree_hash,
                parent: None,
                filed_at: now.to_rfc3339(),
                state: "queued".to_string(),
                score: None,
                scored_at: None,
                ours: true,
                mechanism,
                conditions,
            },
            ready_at,
            planned_score: self.default_official_score,
        };
        self.pending.push(entry);
        self.stats.accepted_submissions += 1;

        if self.switches.drop_reply {
            self.stats.dropped_reply_submissions += 1;
            return Ok(OfficialSubmitResponse::Unknown);
        }

        Ok(OfficialSubmitResponse::Accepted { id: item_id })
    }

    fn wait(
        &mut self,
        official_id: &str,
        timeout_s: f64,
        now: DateTime<Utc>,
    ) -> Result<OfficialWaitResponse> {
        let effective_now = now + Duration::milliseconds((timeout_s.max(0.0) * 1000.0) as i64);
        self.advance(effective_now);
        self.stats.wait_calls += 1;
        self.record_call(now);

        let pass_mark = self.switches.bar + self.switches.step;
        let all = self.all_items_snapshot();
        let item = all
            .into_iter()
            .find(|i| i.id == official_id)
            .ok_or_else(|| {
                ReleaseError::MockServer(format!("unknown official id: {official_id}"))
            })?;

        let promoted = item.score.map(|s| s >= pass_mark).unwrap_or(false);
        Ok(OfficialWaitResponse {
            id: item.id,
            state: item.state,
            score: item.score,
            promoted,
            conditions: item.conditions,
        })
    }

    fn stats(&self) -> MockServerStats {
        self.stats.clone()
    }

    fn switches(&self) -> &MockServerSwitches {
        &self.switches
    }

    fn switches_mut(&mut self) -> &mut MockServerSwitches {
        &mut self.switches
    }
}

fn check_rate_limit_common(
    call_timestamps: &[DateTime<Utc>],
    switches: &MockServerSwitches,
    now: DateTime<Utc>,
) -> Option<String> {
    if switches.min_seconds_between_calls > 0 {
        if let Some(&last) = call_timestamps.last() {
            let elapsed = (now - last).num_seconds();
            if elapsed < switches.min_seconds_between_calls as i64 {
                return Some("rate_limit".to_string());
            }
        }
    }
    if let Some((max_calls, window_secs)) = switches.window_rate_limit {
        let window_start = now - Duration::seconds(window_secs as i64);
        let in_window = call_timestamps
            .iter()
            .filter(|&&t| t >= window_start && t <= now)
            .count();
        if in_window >= max_calls {
            return Some("rate_limit".to_string());
        }
    }
    None
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if name_s == "__pycache__" || name_s.ends_with(".pyc") {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        let meta = fs::symlink_metadata(&s)?;
        if meta.file_type().is_dir() {
            copy_dir_recursive(&s, &d)?;
        } else if meta.file_type().is_file() {
            fs::copy(&s, &d)?;
            #[cfg(unix)]
            {
                fs::set_permissions(&d, meta.permissions())?;
            }
        }
    }
    Ok(())
}

fn replace_noise_official_state(noise_text: &str, state_dir: &Path) -> String {
    let escaped = state_dir.to_string_lossy().replace('\\', "\\\\");
    let mut out = String::new();
    let mut replaced = false;
    for line in noise_text.lines() {
        if line.trim_start().starts_with("official_state") {
            out.push_str(&format!("official_state = \"{escaped}\"\n"));
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        out.push_str(&format!("official_state = \"{escaped}\"\n"));
    }
    out
}
