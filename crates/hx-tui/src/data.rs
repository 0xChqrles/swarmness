//! Everything the screens know, read from the ledger without ever writing to it.
//!
//! - A read error is an error: the caller keeps the last good picture and says so. Nothing here
//!   turns a failed query into an empty list.
//! - Results behind the embargo are not loaded at all, so no view can leak them.
//! - A blind pair carries two texts and what is needed to record the vote; where the texts come
//!   from never leaves this file.
//! - A planted check ([`ActionRecord::canary`]) is stripped here while it is unresolved: the
//!   screens cannot give away what they do not know.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Utc};
use hx_adapters::quota::{
    default_window_duration, evaluate_window_pace_with_share, WindowSample, DEFAULT_BURST_B,
};
use hx_bench::debrief::DebriefTranscriptLine;
use hx_bench::doctor::{
    load_attest_store_from_ledger, run_doctor, DoctorConfig, DoctorItemSpec, Provider, DOCTOR_ITEMS,
};
use hx_bench::morning::{
    open_verified_ledger, read_status_view_from, NeedsDecisionItem, StatusView,
};
use hx_core::{
    build_hard_ledger_header, build_team_feed, effective_strategist_mode, is_strategist_enabled,
    list_effective_provider_slots, list_proposals, list_routing_rules, load_charter,
    load_fleet_config, sha256_hex, DoneRule, EmbargoedLegs, FeedItem, FleetResourceConfig,
    HardLedgerHeader, JudgeLock, Ledger, MeasurementPlan, ProposalRecord, ProviderSlot,
    RoutingRule, StrategistMode,
};
use hx_judge::SplitMix64;
use hx_release::actuator::{list_actions, ActionRecord, ActionState};
use hx_release::controller::{load_release, ReleaseRecord};
use hx_release::export::ExportReport;
use hx_release::rule::{THRESHOLD_NEVER_BELOW, THRESHOLD_RELEASE_NOW};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

use crate::landscape::{self, Landscape};

type Read<T> = Result<T, Box<dyn std::error::Error>>;

/// Two texts and nothing about where they come from.
#[derive(Debug, Clone, PartialEq)]
pub struct BlindPair {
    pub set: String,
    pub goal: Option<String>,
    pub pair: String,
    /// What the rating is for. It would tell the owner which pairs are checks: never shown.
    pub(crate) use_kind: String,
    pub left: String,
    pub right: String,
    pub(crate) left_is_a: bool,
}

impl BlindPair {
    pub fn key(&self) -> String {
        format!("{}/{}", self.set, self.pair)
    }
}

/// Something that leaves the machine only with the owner's word.
#[derive(Debug, Clone, PartialEq)]
pub enum Approval {
    Action(ActionRecord),
    Release(ReleaseRecord),
}

impl Approval {
    pub fn id(&self) -> &str {
        match self {
            Self::Action(a) => &a.id,
            Self::Release(r) => &r.id,
        }
    }

    /// Hash of exactly what would be sent.
    pub fn digest(&self) -> &str {
        match self {
            Self::Action(a) => &a.payload,
            Self::Release(r) => &r.tree,
        }
    }

    pub fn is_approved(&self) -> bool {
        match self {
            Self::Action(a) => matches!(a.state, ActionState::Approved | ActionState::Handed),
            Self::Release(r) => r.state.as_str() == "approved",
        }
    }

    /// Handed over: the owner carries it out, and it can no longer be taken back.
    pub fn is_handed(&self) -> bool {
        matches!(self, Self::Action(a) if a.state == ActionState::Handed)
    }
}

/// One thing that waits for the owner, whatever it is.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// The swarm is held up, or a check needs a look: the ledger's own list.
    Alert(Alert),
    Approval(Approval),
    Proposal(ProposalRecord),
    /// Blind pairs, rated one after another.
    Ratings(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub kind: String,
    pub record: Option<String>,
    pub summary: String,
    pub action: String,
}

impl Ask {
    /// Stable name, so a selection survives a reload.
    pub fn key(&self) -> String {
        match self {
            Self::Alert(a) => format!("alert:{}:{}", a.kind, a.record.as_deref().unwrap_or("")),
            Self::Approval(a) => a.id().to_string(),
            Self::Proposal(p) => p.id.clone(),
            Self::Ratings(_) => "ratings".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegVerdict {
    pub id: String,
    pub outcome: String,
    pub mean: f64,
    pub se: f64,
    /// `measured`, `graded` or `observed`: what kind of number this is.
    pub origin: String,
    /// What the number counts, when the pack that judged it says so.
    pub unit: Option<String>,
}

/// One session, without what is heavy to read: see [`load_leg_detail`].
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    pub id: String,
    pub question: Option<String>,
    pub statement: String,
    pub pool: Option<String>,
    pub family: String,
    pub provider: String,
    pub model: String,
    pub state: String,
    pub unsteered: bool,
    /// Finished, and its result may not be read yet.
    pub sealed: bool,
    pub end_class: Option<String>,
    pub base: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub agent_seconds: Option<f64>,
    /// Newest first. Empty while sealed.
    pub verdicts: Vec<LegVerdict>,
}

impl Leg {
    pub fn is_live(&self) -> bool {
        matches!(self.state.as_str(), "starting" | "running" | "waiting")
    }

    /// A debrief needs a finished leg.
    pub fn can_debrief(&self) -> bool {
        !matches!(self.state.as_str(), "starting" | "running")
    }
}

/// Brief, result and debrief of one leg, read when it is opened.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LegDetail {
    pub brief: String,
    pub result: Option<LegResult>,
    /// Who spoke, and what they said.
    pub talk: Vec<(String, String)>,
    pub question_state: Option<String>,
    /// The owner put its question ahead of the others.
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LegResult {
    pub answer: String,
    pub summary: String,
    pub evidence: Vec<String>,
    pub surprises: Vec<String>,
    pub unfinished: String,
}

/// One turn of the conversation with the strategist.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub at: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DoctorRow {
    pub id: String,
    pub blocking: bool,
    pub by_owner: bool,
    pub summary: String,
    /// `(tool, answer)`; tools the item does not concern are left out.
    pub answers: Vec<(&'static str, String)>,
}

/// One window of a subscription.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub name: String,
    /// `None` when the last reading is older than the reset it announced.
    pub used: Option<f64>,
    /// Use allowed at this moment by the pace and by the owner's limit.
    pub allowed: Option<f64>,
    /// Over its pace: no new leg before this moment.
    pub rests_until: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub slot: ProviderSlot,
    /// Empty when nothing was ever read: unknown, which is not the same as free.
    pub windows: Vec<Window>,
}

impl Slot {
    /// No new leg before this moment: every window has to be back in its pace.
    pub fn rests_until(&self) -> Option<f64> {
        self.windows
            .iter()
            .filter_map(|w| w.rests_until)
            .reduce(f64::max)
    }

    /// The window that holds this slot back, or the fullest one.
    pub fn tightest(&self) -> Option<&Window> {
        self.windows.iter().max_by(|a, b| {
            let key = |w: &Window| {
                (
                    w.rests_until.is_some(),
                    w.used.unwrap_or(0.0) / w.allowed.unwrap_or(1.0).max(0.01),
                )
            };
            let (a, b) = (key(a), key(b));
            a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub id: String,
    pub statement: String,
    pub state: String,
    /// `proposed`, `building`, `tested` or `locked`: how far its judge is. `None` without one.
    pub judge: Option<String>,
    pub done: Option<DoneRule>,
    /// What the done rule counts: what was read outside, or the best version accepted so far. When
    /// and how much, oldest first.
    pub readings: Vec<(f64, f64)>,
    /// What one point of it is, when a program counts it.
    pub unit: Option<String>,
    /// What the judge says it cannot see.
    pub blind: Vec<String>,
    /// How often the owner preferred the newest version, and in how many blind pairs.
    pub preferred: Option<(usize, usize)>,
    /// Newest first.
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub kind: String,
    pub statement: String,
    pub state: String,
}

/// A way to tell when the goal is done, written by an agent. Only the owner can adopt one.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub id: String,
    pub goal: String,
    pub family: Option<String>,
    pub summary: String,
    pub done: Option<DoneRule>,
    /// What it says it cannot see.
    pub blind: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Strategist {
    pub enabled: bool,
    pub mode: StrategistMode,
    pub provider: String,
    pub notebook: Option<String>,
    pub free_lane: Option<String>,
    pub messages: Vec<Message>,
    /// Written by a program from the ledger. No model and no key can change it.
    pub header: Option<HardLedgerHeader>,
}

/// A tree that was measured as a whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Base {
    pub id: String,
    pub parent: Option<String>,
    pub pieces: usize,
    /// Against its parent, all pieces together. `None` when it was never measured whole.
    pub verdict: Option<LegVerdict>,
    /// It was, and that result may not be read yet.
    pub sealed: bool,
}

/// Complete picture of `$HX_HOME` at one moment.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub initialized: bool,
    pub status: Option<StatusView>,
    pub goal: Option<Goal>,
    pub landscape: Landscape,
    pub bases: Vec<Base>,
    /// Newest first.
    pub feed: Vec<FeedItem>,
    /// Records the embargo holds back from the feed.
    pub sealed: usize,
    pub asks: Vec<Ask>,
    /// Approved and not sent yet: these can still be revoked.
    pub approved: Vec<Approval>,
    /// What each release would send, by its id. Missing when no report about that very tree is
    /// stored.
    pub exports: BTreeMap<String, ExportReport>,
    /// Valid measurement plans of goals in draft, which nobody adopted.
    pub plans: Vec<Plan>,
    pub(crate) unit: Unit,
    pub proposals: Vec<ProposalRecord>,
    pub pairs: Vec<BlindPair>,
    pub rating_minutes: (f64, f64),
    pub strategist: Strategist,
    pub legs: Vec<Leg>,
    pub slots: Vec<Slot>,
    pub rules: Vec<RoutingRule>,
    pub fleet: FleetResourceConfig,
    pub doctor: Vec<DoctorRow>,
    /// Seconds since the epoch.
    pub read_at: f64,
}

impl Snapshot {
    pub fn empty() -> Self {
        Self {
            initialized: false,
            status: None,
            goal: None,
            landscape: Landscape::default(),
            bases: Vec::new(),
            feed: Vec::new(),
            sealed: 0,
            asks: Vec::new(),
            approved: Vec::new(),
            exports: BTreeMap::new(),
            plans: Vec::new(),
            unit: Unit::default(),
            proposals: Vec::new(),
            pairs: Vec::new(),
            rating_minutes: (0.0, DEFAULT_RATING_MINUTES),
            strategist: Strategist {
                enabled: false,
                mode: StrategistMode::Propose,
                provider: "claude".to_string(),
                notebook: None,
                free_lane: None,
                messages: Vec::new(),
                header: None,
            },
            legs: Vec::new(),
            slots: Vec::new(),
            rules: Vec::new(),
            fleet: FleetResourceConfig::default(),
            doctor: doctor_rows(&BTreeMap::new()),
            read_at: now_secs(Utc::now()),
        }
    }

    /// How many things wait. The blind pairs are one sitting, so one thing.
    pub fn waiting(&self) -> usize {
        self.asks.len()
    }

    pub fn leg(&self, id: &str) -> Option<&Leg> {
        self.legs.iter().find(|l| l.id == id)
    }

    /// Did this leg report something nobody expected? Not the same as working in the free lane.
    pub fn surprised(&self, leg: &str) -> bool {
        self.feed.iter().any(|f| {
            f.record_id == leg
                && f.details["surprises"]
                    .as_array()
                    .is_some_and(|s| !s.is_empty())
        })
    }

    pub fn live_legs(&self) -> usize {
        self.legs.iter().filter(|l| l.is_live()).count()
    }

    /// Legs at work now. A parked leg takes no place, and nothing works while the harness is down.
    pub fn working(&self) -> usize {
        if !self
            .status
            .as_ref()
            .is_some_and(|s| s.controls.supervisor_running)
        {
            return 0;
        }
        let works = |l: &&Leg| matches!(l.state.as_str(), "starting" | "running");
        self.legs.iter().filter(works).count()
    }
}

/// What the release rule can say from the chance alone (D39). Between its two limits it also
/// needs the later chance and the pace of the field, which no record holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    Send,
    Hold,
    Open,
}

pub fn advice(chance: f64) -> (Advice, &'static str) {
    if chance >= THRESHOLD_RELEASE_NOW {
        (Advice::Send, "High enough to send now")
    } else if chance < THRESHOLD_NEVER_BELOW {
        (Advice::Hold, "Too low to send, whatever the field does")
    } else {
        (
            Advice::Open,
            "Your call: the later chance and the pace of the field are not recorded",
        )
    }
}

const DEFAULT_RATING_MINUTES: f64 = 30.0;

pub(crate) fn now_secs(now: DateTime<Utc>) -> f64 {
    now.timestamp_millis() as f64 / 1000.0
}

pub fn is_initialized(home: &Path) -> bool {
    let ledger = home.join("ledger");
    ledger.join("events.jsonl").exists() || ledger.join("view.sqlite").exists()
}

/// Changes whenever something was written, for the cost of three `stat` calls.
pub fn stamp(home: &Path) -> (u64, u128, bool) {
    let log = fs::metadata(home.join("ledger").join("events.jsonl")).ok();
    let modified = log
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    (
        log.map_or(0, |m| m.len()),
        modified,
        home.join("STOP").exists(),
    )
}

/// Reads everything. Never writes, never calls a tool.
pub fn load(home: &Path) -> Result<Snapshot, String> {
    // A home that may not be looked into is not an empty one.
    let dir = home.join("ledger");
    let there = |name: &str| {
        let found = dir.join(name).try_exists();
        found.map_err(|e| format!("{}: {e}", dir.display()))
    };
    if !there("events.jsonl")? && !there("view.sqlite")? {
        return Ok(Snapshot::empty());
    }
    read(home).map_err(|e| e.to_string())
}

fn read(home: &Path) -> Read<Snapshot> {
    let now = Utc::now();
    let verified = open_verified_ledger(home)?;
    let ledger = &verified.ledger;
    let status = read_status_view_from(ledger, home, now)?;
    let conn = ledger.connection();

    let goal_id: Option<String> = conn
        .query_row(
            "SELECT id FROM goal ORDER BY state = 'active' DESC, created_at DESC, id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;

    let unit = Unit::read(ledger)?;
    let mut snap = Snapshot {
        initialized: true,
        unit: unit.clone(),
        landscape: landscape::load(ledger, goal_id.as_deref(), &unit)?,
        bases: read_bases(conn, &unit)?,
        proposals: list_proposals(ledger, None, None)?,
        legs: read_legs(conn, &unit)?,
        slots: read_slots(ledger, now)?,
        rules: list_routing_rules(ledger)?,
        fleet: load_fleet_config(ledger)?,
        doctor: read_doctor(ledger)?,
        read_at: now_secs(now),
        ..Snapshot::empty()
    };

    if let Some(ref id) = goal_id {
        let (state, charter, _, done) = load_charter(ledger, id)?;
        let adopted = read_adopted(ledger, id)?;
        let is_counted = done.as_ref().is_some_and(|d| d.origin == "measured");
        let readings = done
            .as_ref()
            .map(|d| read_readings(conn, id, d, adopted.as_ref(), &unit));
        snap.goal = Some(Goal {
            id: id.clone(),
            statement: charter.goal.statement.clone(),
            state: state.as_str().to_string(),
            judge: conn
                .query_row(
                    "SELECT state FROM judge WHERE goal = ?1 AND state NOT IN ('superseded', \
                     'rejected') ORDER BY state = 'locked' DESC, version DESC LIMIT 1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?,
            done,
            readings: readings.transpose()?.unwrap_or_default(),
            unit: unit.name().filter(|_| is_counted),
            blind: adopted.map_or(Vec::new(), |p| {
                p.blind_spot.into_iter().map(|b| b.text).collect()
            }),
            preferred: read_preferred(conn, id)?,
            questions: read_questions(conn, id)?,
        });
        snap.rating_minutes.1 = charter
            .budget
            .owner_minutes_per_week
            .unwrap_or(DEFAULT_RATING_MINUTES);
        snap.rating_minutes.0 = status
            .goals
            .iter()
            .find(|g| g.goal_id == *id)
            .map_or(0.0, |g| g.owner_rating_minutes_week);
        snap.strategist = Strategist {
            enabled: is_strategist_enabled(ledger, id)?,
            mode: effective_strategist_mode(ledger, id, &charter)?,
            provider: charter
                .strategist
                .provider
                .clone()
                .unwrap_or_else(|| "claude".to_string()),
            notebook: read_notebook(ledger, id)?,
            free_lane: read_free_lane(ledger, id)?,
            messages: read_messages(ledger, id)?,
            header: Some(build_hard_ledger_header(ledger, id)?),
        };
    }

    let hidden;
    (snap.feed, snap.sealed, hidden) = read_feed(ledger, &unit)?;
    snap.pairs = read_pairs(ledger)?;

    let (staged, approved) = read_approvals(ledger)?;
    snap.exports = read_exports(ledger, staged.iter().chain(&approved));
    snap.approved = approved;
    snap.plans = read_plans(ledger)?;
    snap.asks = collect_asks(
        read_alerts(conn, &status.needs_decision, &hidden, &snap.plans)?,
        staged,
        &snap.proposals,
        snap.pairs.len(),
    );
    snap.status = Some(status);
    Ok(snap)
}

/// What the ledger says needs a look, without what may not be known yet.
fn read_alerts(
    conn: &Connection,
    needs: &[NeedsDecisionItem],
    hidden: &BTreeSet<String>,
    plans: &[Plan],
) -> Read<Vec<Alert>> {
    let breaks: BTreeSet<String> = conn
        .prepare("SELECT id FROM question WHERE kind = 'break'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut alerts = Vec::new();
    for need in needs {
        let about =
            |ids: &BTreeSet<String>| need.record_id.as_ref().is_some_and(|r| ids.contains(r));
        // Actions are read apart, planted ones included: this list leaves those out, and an
        // owner who compares the two would know which one is the test.
        if about(hidden)
            || matches!(
                need.kind.as_str(),
                "action_awaits_approval" | "action_manual_pending"
            )
        {
            continue;
        }
        // While nobody has written a plan, nothing waits for the owner (spec 09 section 10.3).
        if need.kind == "plan_awaits_owner"
            && !plans
                .iter()
                .any(|p| need.record_id.as_ref() == Some(&p.goal))
        {
            continue;
        }
        let blind = about(&breaks);
        // Blocked checks have no name here, so two of them are the same thing to the owner.
        let is_twin = |a: &Alert| a.record.is_none() && a.kind == need.kind;
        if blind && alerts.iter().any(is_twin) {
            continue;
        }
        alerts.push(Alert {
            kind: need.kind.clone(),
            record: need.record_id.clone().filter(|_| !blind),
            summary: if blind {
                "A check of the judge is blocked".to_string()
            } else {
                need.summary.clone()
            },
            action: need.action.clone(),
        });
    }
    Ok(alerts)
}

/// One list, what holds the swarm up first.
fn collect_asks(
    alerts: Vec<Alert>,
    staged: Vec<Approval>,
    proposals: &[ProposalRecord],
    pairs: usize,
) -> Vec<Ask> {
    let mut covered: BTreeSet<&str> = staged.iter().map(Approval::id).collect();
    covered.extend(
        proposals
            .iter()
            .filter(|p| p.state == "staged")
            .map(|p| p.id.as_str()),
    );
    let mut asks: Vec<Ask> = alerts
        .into_iter()
        .filter(|a| !a.record.as_deref().is_some_and(|r| covered.contains(r)))
        .filter(|a| !(a.kind == "ratings_needed" && pairs > 0))
        .map(Ask::Alert)
        .collect();
    asks.extend(staged.into_iter().map(Ask::Approval));
    asks.extend(
        proposals
            .iter()
            .filter(|p| p.state == "staged")
            .cloned()
            .map(Ask::Proposal),
    );
    if pairs > 0 {
        asks.push(Ask::Ratings(pairs));
    }
    asks
}

fn read_approvals(ledger: &Ledger) -> Read<(Vec<Approval>, Vec<Approval>)> {
    let mut all = Vec::new();
    for mut action in list_actions(ledger, None, None)? {
        // The owner's screen must not know which item is the planted one.
        action.canary = false;
        if let Some(Value::Object(ref mut approval)) = action.approval {
            approval.retain(|k, _| !k.contains("canary"));
        }
        if matches!(
            action.state,
            ActionState::Staged | ActionState::Approved | ActionState::Handed
        ) {
            all.push(Approval::Action(action));
        }
    }
    let mut stmt = ledger
        .connection()
        .prepare("SELECT id FROM release WHERE state IN ('staged', 'approved')")?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in ids {
        all.extend(load_release(ledger, &id)?.map(Approval::Release));
    }
    // By id: the order must not depend on what was touched last.
    all.sort_by_key(|a| natural(a.id()));
    let (approved, waiting) = all
        .into_iter()
        .partition(|a| a.is_approved() && !a.is_handed());
    Ok((waiting, approved))
}

/// The report that the export filter wrote about the exact tree of each release.
fn read_exports<'a>(
    ledger: &Ledger,
    list: impl Iterator<Item = &'a Approval>,
) -> BTreeMap<String, ExportReport> {
    let mut out = BTreeMap::new();
    for approval in list {
        let Approval::Release(r) = approval else {
            continue;
        };
        let raw = r.export_report_hash.as_deref();
        let raw = raw.and_then(|h| ledger.read_blob(h).ok());
        let report = raw.and_then(|b| serde_json::from_slice::<ExportReport>(&b).ok());
        out.extend(
            report
                .filter(|x| x.tree == r.tree)
                .map(|x| (r.id.clone(), x)),
        );
    }
    out
}

/// The unit of the pack in use, for the verdicts that its own judge gave.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unit {
    /// The pack's own hash, and the locks of the judges that cover this very pack.
    locks: Vec<String>,
    name: String,
}

impl Unit {
    pub(crate) fn read(ledger: &Ledger) -> Read<Self> {
        let pack = ledger.get_state("pack")?.unwrap_or_default();
        let text = |key: &str| pack[key].as_str().unwrap_or_default().to_string();
        let file = blob_text(ledger, Some(&text("config")));
        let file = file.and_then(|t| t.parse::<toml::Table>().ok());
        let name = file
            .as_ref()
            .and_then(|t| t.get("pack")?.get("unit")?.as_str());
        let mut stmt = ledger
            .connection()
            .prepare("SELECT lock_hash FROM judge WHERE lock_hash IS NOT NULL")?;
        let judges: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let of_this_pack = |lock: &String| {
            JudgeLock::load(ledger, lock).is_some_and(|l| l.covers_pack_toml(&text("config")))
        };
        let own = Some(text("judge_lock"));
        Ok(Self {
            locks: own
                .into_iter()
                .chain(judges.into_iter().filter(of_this_pack))
                .collect(),
            // A pack that calls it "unit" says nothing.
            name: name
                .filter(|n| *n != "unit")
                .unwrap_or_default()
                .to_string(),
        })
    }

    pub(crate) fn of(&self, lock: &str) -> Option<String> {
        self.name().filter(|_| self.locks.iter().any(|l| l == lock))
    }

    fn name(&self) -> Option<String> {
        Some(self.name.clone()).filter(|n| !n.is_empty())
    }
}

/// The questions of the goal, newest first. Checks of the judge are not among them.
fn read_questions(conn: &Connection, goal: &str) -> Read<Vec<Question>> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, statement, state FROM question \
         WHERE goal = ?1 AND kind NOT IN ('break', 'judge-build') ORDER BY created_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([goal], |r| {
        Ok(Question {
            id: r.get(0)?,
            kind: r.get(1)?,
            statement: r.get(2)?,
            state: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// How often the owner preferred the new version at the last promotion, and in how many pairs.
/// In such a pair `a` is always the new one. A tie counts for neither.
fn read_preferred(conn: &Connection, goal: &str) -> Read<Option<(usize, usize)>> {
    let sql = "SELECT sum(r.choice = 'a'), count(*) FROM rating r \
               WHERE r.use = 'promotion' AND r.choice <> 'tie' AND r.set_id = \
                     (SELECT p.set_id FROM rating p JOIN anchor_set s ON p.set_id = s.id \
                      WHERE s.goal = ?1 AND p.use = 'promotion' \
                      ORDER BY p.rated_at DESC, p.seq DESC LIMIT 1)";
    let (new, of): (Option<usize>, usize) =
        conn.query_row(sql, [goal], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(new.map(|n| (n, of)))
}

/// The plan that the owner adopted.
fn read_adopted(ledger: &Ledger, goal: &str) -> Read<Option<MeasurementPlan>> {
    let sql = "SELECT p.plan_hash FROM judge k JOIN plan p ON k.plan = p.id \
               WHERE k.goal = ?1 AND k.state <> 'rejected' ORDER BY k.version DESC LIMIT 1";
    let hash: Option<String> = ledger
        .connection()
        .query_row(sql, [goal], |r| r.get(0))
        .optional()?;
    let file = blob_text(ledger, hash.as_deref());
    Ok(file.and_then(|t| toml::from_str(&t).ok()))
}

/// Where the done rule stands: what was read outside, or the score of the best version that the
/// judge accepted. A score counts only where the deciding stage measures what the rule asks for,
/// and where it has no error: the best of many noisy scores is luck. It has to be a count in the
/// unit of the pack in use, given by that pack's judge, for a question of this goal, and more of
/// it has to be better. Otherwise nothing is said. What is sealed is left out.
fn read_readings(
    conn: &Connection,
    goal: &str,
    done: &DoneRule,
    plan: Option<&MeasurementPlan>,
    unit: &Unit,
) -> Read<Vec<(f64, f64)>> {
    let metric = Some(done.metric.as_str());
    let decides = plan.is_some_and(|p| {
        let mut stages = p.stage.iter();
        stages.any(|s| s.decides && s.metric.as_deref() == metric)
    });
    let climbs = matches!(done.op.as_str(), ">=" | "==");
    let is_whole = |v: f64| v.fract() == 0.0;
    let is_measured = match done.origin.as_str() {
        "observed" => false,
        "measured" if decides && climbs && done.value > 1.0 && is_whole(done.value) => true,
        _ => return Ok(Vec::new()),
    };
    let sql = if is_measured {
        "SELECT v.at, avg(t.score), COALESCE(s.leg, ''), COALESCE(s.question, l.question), \
                v.judge_lock \
         FROM verdict v JOIN series s ON v.series = s.id JOIN job j ON j.series = s.id \
              JOIN trial t ON t.job = j.id AND t.artifact = s.artifact \
              LEFT JOIN leg l ON s.leg = l.id \
              JOIN question q ON q.id = COALESCE(s.question, l.question) \
         WHERE v.outcome = 'accepted' AND v.se = 0 AND s.use IN ('candidate', 'stack') \
               AND t.lead_in = 0 AND t.interrupted = 0 AND t.score IS NOT NULL \
               AND ?1 <> '' AND q.goal = ?2 \
         GROUP BY v.id ORDER BY v.at, v.id"
    } else {
        "SELECT read_at, value, '', NULL, '' FROM observation \
         WHERE metric = ?1 AND unexplained = 0 AND ?2 <> '' ORDER BY read_at, id"
    };
    let embargo = EmbargoedLegs::load(conn)?;
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([&done.metric, goal])?;
    let mut out: Vec<(f64, f64)> = Vec::new();
    while let Some(r) = rows.next()? {
        let (leg, question): (String, Option<String>) = (r.get(2)?, r.get(3)?);
        if !leg.is_empty() && embargo.covers(&leg, question.as_deref()) {
            continue;
        }
        let at = landscape::epoch(&r.get::<_, String>(0)?).unwrap_or(0.0);
        let mut value: f64 = r.get(1)?;
        let counts = || Read::Ok(unit.of(&r.get::<_, String>(4)?).is_some() && is_whole(value));
        if is_measured && !counts()? {
            continue;
        }
        if let Some(best) = out.last().filter(|_| is_measured) {
            value = value.max(best.1);
        }
        out.push((at, value));
    }
    Ok(out)
}

fn read_plans(ledger: &Ledger) -> Read<Vec<Plan>> {
    let mut stmt = ledger.connection().prepare(
        "SELECT p.id, p.plan_hash, l.family, p.goal FROM plan p JOIN goal g ON p.goal = g.id \
              LEFT JOIN leg l ON p.leg = l.id \
         WHERE p.valid = 1 AND g.state = 'draft' ORDER BY p.at, p.id",
    )?;
    let rows = stmt.query_map([], |r| {
        let (id, hash, family): (_, String, _) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let file = blob_text(ledger, Some(&hash));
        let plan = file.and_then(|t| toml::from_str::<MeasurementPlan>(&t).ok());
        let blind = plan.iter().flat_map(|p| &p.blind_spot);
        Ok(Plan {
            id,
            goal: r.get(3)?,
            family,
            blind: blind.map(|b| b.text.clone()).collect(),
            summary: plan
                .as_ref()
                .map_or(String::new(), |p| p.plan.summary.clone()),
            done: plan.and_then(|p| p.decision?.done_rule),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Sort key that puts `q9` before `q10`.
pub(crate) fn natural(id: &str) -> (String, u64) {
    let cut = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
    (id[..cut].to_string(), id[cut..].parse().unwrap_or(u64::MAX))
}

fn read_bases(conn: &Connection, unit: &Unit) -> Read<Vec<Base>> {
    let embargo = EmbargoedLegs::load(conn)?;
    let mut stmt = conn.prepare(
        "SELECT b.id, b.parent, b.pieces, v.id, v.mean, v.se, v.outcome, \
                s.leg, COALESCE(s.question, l.question), v.origin, v.judge_lock \
         FROM base b LEFT JOIN verdict v ON b.verdict = v.id \
              LEFT JOIN series s ON v.series = s.id LEFT JOIN leg l ON s.leg = l.id \
         ORDER BY b.since, b.id",
    )?;
    let rows = stmt.query_map([], |r| {
        let pieces: String = r.get(2)?;
        let (leg, question): (Option<String>, Option<String>) = (r.get(7)?, r.get(8)?);
        let sealed = leg.is_some_and(|l| embargo.covers(&l, question.as_deref()));
        let verdict = match r.get::<_, Option<String>>(3)?.filter(|_| !sealed) {
            Some(id) => Some(LegVerdict {
                id,
                mean: r.get(4)?,
                se: r.get(5)?,
                outcome: r.get(6)?,
                origin: r.get(9)?,
                unit: unit.of(&r.get::<_, String>(10)?),
            }),
            None => None,
        };
        Ok(Base {
            id: r.get(0)?,
            parent: r.get(1)?,
            pieces: serde_json::from_str::<Vec<Value>>(&pieces).map_or(0, |p| p.len()),
            verdict,
            sealed,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The team feed, newest first, how many records it holds back, and which. Measured ceilings are
/// added to it, and to every result the leg, pool and base it belongs to. What comes from a sealed
/// leg is dropped here whatever its kind, and nothing of a `break` question is even counted.
fn read_feed(ledger: &Ledger, unit: &Unit) -> Read<(Vec<FeedItem>, usize, BTreeSet<String>)> {
    let conn = ledger.connection();
    let embargo = EmbargoedLegs::load(conn)?;
    let mut feed = build_team_feed(ledger, None, None)?;
    let mut stmt = conn.prepare(
        "SELECT v.id, 'verdict', v.at, '', s.leg, COALESCE(l.question, s.question), q.kind, \
                q.goal, json_object('leg', s.leg, 'family', l.family, 'base', s.base, \
                'use', s.use, 'pool', q.pool, 'unsteered', q.unsteered, 'asked', q.statement, \
                'origin', v.origin, 'lock', v.judge_lock) \
         FROM verdict v JOIN series s ON v.series = s.id LEFT JOIN leg l ON s.leg = l.id \
              LEFT JOIN question q ON COALESCE(s.question, l.question) = q.id \
         WHERE s.use <> 'exploit' AND v.outcome <> 'continue' \
         UNION ALL \
         SELECT l.id, 'leg_outcome', '', '', l.id, l.question, q.kind, q.goal, '{}' \
         FROM leg l JOIN question q ON l.question = q.id WHERE q.kind = 'measure-design' \
         UNION ALL \
         SELECT c.id, c.kind, c.added_at, c.statement, c.leg, l.question, q.kind, q.goal, \
                json_object('leg', c.leg, 'family', l.family, 'base', c.base, 'origin', c.origin, \
                'pool', COALESCE(c.pool, q.pool, c.removed), 'unsteered', q.unsteered, \
                'value', c.value, 'se', c.se, 'jobs_used', c.jobs, 'stale', c.stale, \
                'reopened_by', c.reopened_by, 'verdict', c.verdict, 'evidence', json(c.evidence), \
                'depends_on', json(COALESCE(c.depends_on, '[]'))) \
         FROM claim c LEFT JOIN leg l ON c.leg = l.id LEFT JOIN question q ON l.question = q.id \
         WHERE c.kind IN ('price', 'card', 'closure', 'issue') AND c.withdrawn = 0 \
               AND c.embargo IS NULL",
    )?;
    let mut facts: BTreeMap<String, Value> = BTreeMap::new();
    let mut hidden: BTreeSet<String> = BTreeSet::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (id, kind): (String, String) = (r.get(0)?, r.get(1)?);
        let (leg, question): (Option<String>, Option<String>) = (r.get(4)?, r.get(5)?);
        let asked: Option<String> = r.get(6)?;
        if asked.as_deref() == Some("break") {
            hidden.insert(id);
            continue;
        }
        if leg.is_some_and(|l| embargo.covers(&l, question.as_deref())) {
            feed.withheld_embargoed += 1;
            hidden.insert(id);
            continue;
        }
        let more: Value = serde_json::from_str(&r.get::<_, String>(8)?)?;
        if kind == "price" {
            feed.items.push(FeedItem {
                ts: r.get(2)?,
                kind,
                record_id: id,
                goal_id: r.get(7)?,
                summary: r.get(3)?,
                details: more,
            });
        } else {
            let mut more = more;
            if asked.as_deref() == Some("measure-design") {
                more["designs"] = Value::Bool(true);
            }
            if let Some(unit) = more["lock"].as_str().and_then(|l| unit.of(l)) {
                more["unit"] = Value::String(unit);
            }
            facts.insert(id, more);
        }
    }
    feed.items.retain(|i| !hidden.contains(&i.record_id));
    for item in &mut feed.items {
        if let (Some(Value::Object(more)), Value::Object(own)) =
            (facts.remove(&item.record_id), &mut item.details)
        {
            own.extend(more);
        }
    }
    feed.items
        .sort_by_cached_key(|i| std::cmp::Reverse((i.ts.clone(), natural(&i.record_id))));
    Ok((feed.items, feed.withheld_embargoed, hidden))
}

fn read_legs(conn: &Connection, unit: &Unit) -> Read<Vec<Leg>> {
    let embargo = EmbargoedLegs::load(conn)?;
    let mut verdicts: BTreeMap<String, Vec<LegVerdict>> = BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT s.leg, v.id, v.outcome, v.mean, v.se, v.origin, v.judge_lock \
         FROM verdict v JOIN series s ON v.series = s.id \
         WHERE s.leg IS NOT NULL AND s.use <> 'exploit' AND v.outcome <> 'continue' \
         ORDER BY v.at DESC, v.id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            LegVerdict {
                id: r.get(1)?,
                outcome: r.get(2)?,
                mean: r.get(3)?,
                se: r.get(4)?,
                origin: r.get(5)?,
                unit: unit.of(&r.get::<_, String>(6)?),
            },
        ))
    })?;
    for row in rows {
        let (leg, verdict) = row?;
        verdicts.entry(leg).or_default().push(verdict);
    }

    let mut stmt = conn.prepare(
        "SELECT l.id, l.question, COALESCE(q.statement, ''), q.pool, l.family, l.provider, \
                l.model, l.state, COALESCE(q.unsteered, 0), l.end_class, l.base, l.started_at, \
                l.ended_at, l.agent_seconds \
         FROM leg l LEFT JOIN question q ON l.question = q.id \
         WHERE l.purpose = 'work' AND COALESCE(q.kind, 'build') <> 'break' \
         ORDER BY l.state IN ('running', 'starting', 'waiting') DESC, l.started_at DESC, l.id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Leg {
            id: r.get(0)?,
            question: r.get(1)?,
            statement: r.get(2)?,
            pool: r.get(3)?,
            family: r.get(4)?,
            provider: r.get(5)?,
            model: r.get(6)?,
            state: r.get(7)?,
            unsteered: r.get::<_, i64>(8)? != 0,
            sealed: false,
            end_class: r.get(9)?,
            base: r.get(10)?,
            started_at: r.get(11)?,
            ended_at: r.get(12)?,
            agent_seconds: r.get(13)?,
            verdicts: Vec::new(),
        })
    })?;
    let mut legs = Vec::new();
    for row in rows {
        let mut leg = row?;
        leg.sealed = embargo.covers(&leg.id, leg.question.as_deref());
        if !leg.sealed {
            leg.verdicts = verdicts.remove(&leg.id).unwrap_or_default();
        }
        legs.push(leg);
    }
    Ok(legs)
}

fn blob_text(ledger: &Ledger, hash: Option<&str>) -> Option<String> {
    let bytes = ledger.read_blob(hash.filter(|h| !h.is_empty())?).ok()?;
    String::from_utf8(bytes).ok()
}

/// Brief, result and debrief of one leg. The result of a sealed leg stays unread, and a `break`
/// leg does not exist here.
pub fn load_leg_detail(home: &Path, leg: &str) -> Result<LegDetail, String> {
    let read = || -> Read<LegDetail> {
        let verified = open_verified_ledger(home)?;
        let ledger = &verified.ledger;
        let conn = ledger.connection();
        let (question, brief, result): (Option<String>, String, Option<String>) = conn.query_row(
            "SELECT l.question, l.brief_hash, l.result_hash \
             FROM leg l LEFT JOIN question q ON l.question = q.id \
             WHERE l.id = ?1 AND l.purpose = 'work' AND COALESCE(q.kind, 'build') <> 'break'",
            [leg],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let asked: Option<(String, bool)> = conn
            .query_row(
                "SELECT state, pinned FROM question WHERE id = ?1",
                [&question],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let sealed = EmbargoedLegs::load(conn)?.covers(leg, question.as_deref());
        let result = blob_text(ledger, result.as_deref())
            .filter(|_| !sealed)
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .map(|v| {
                let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let list = |k: &str| {
                    v.get(k)
                        .and_then(Value::as_array)
                        .map_or_else(Vec::new, |a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                };
                LegResult {
                    answer: text("answer"),
                    summary: text("summary"),
                    evidence: list("evidence"),
                    surprises: list("surprises"),
                    unfinished: text("unfinished"),
                }
            });
        let mut stmt = conn.prepare(
            "SELECT transcript_hash FROM debrief WHERE leg = ?1 ORDER BY started_at, id",
        )?;
        let hashes: Vec<String> = stmt
            .query_map([leg], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut talk = Vec::new();
        for hash in hashes {
            for line in blob_text(ledger, Some(&hash)).unwrap_or_default().lines() {
                if let Ok(turn) = serde_json::from_str::<DebriefTranscriptLine>(line) {
                    talk.push((turn.role, turn.content));
                }
            }
        }
        Ok(LegDetail {
            brief: blob_text(ledger, Some(&brief)).unwrap_or_default(),
            result,
            talk,
            pinned: asked.as_ref().is_some_and(|q| q.1),
            question_state: asked.map(|q| q.0),
        })
    };
    read().map_err(|e| e.to_string())
}

fn read_notebook(ledger: &Ledger, goal: &str) -> Read<Option<String>> {
    Ok(ledger
        .get_state(&format!("strategist_note:{goal}"))?
        .and_then(|v| blob_text(ledger, v.get("notebook").and_then(Value::as_str))))
}

/// The lane the strategist cannot touch: one that is set up, or an unsteered question at work.
fn read_free_lane(ledger: &Ledger, goal: &str) -> Read<Option<String>> {
    let lane = ledger
        .get_state(&format!("unsteered_lane:{goal}"))?
        .and_then(|v| v.get("lane_id").and_then(Value::as_str).map(str::to_string));
    if lane.is_some() {
        return Ok(lane);
    }
    Ok(ledger
        .connection()
        .query_row(
            "SELECT id FROM question WHERE unsteered = 1 AND state <> 'closed' \
             ORDER BY created_at DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

fn read_messages(ledger: &Ledger, goal: &str) -> Read<Vec<Message>> {
    let mut stmt = ledger.connection().prepare(
        "SELECT digest_hash, COALESCE(ended_at, started_at) FROM strategist_run \
         WHERE goal = ?1 AND digest_hash IS NOT NULL ORDER BY started_at, id",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([goal], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(hash, at)| {
            let text = strip_hard_header(&blob_text(ledger, Some(&hash))?);
            (!text.is_empty()).then_some(Message { at, text })
        })
        .collect())
}

/// Pairs nobody rated yet, from every set, newest set first.
fn read_pairs(ledger: &Ledger) -> Read<Vec<BlindPair>> {
    let conn = ledger.connection();
    let rated: BTreeSet<(String, String)> = conn
        .prepare("SELECT set_id, pair FROM rating")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut stmt = conn.prepare(
        "SELECT id, goal, set_hash, items, pairs FROM anchor_set ORDER BY at DESC, id DESC",
    )?;
    let sets: Vec<(String, Option<String>, String, String, String)> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;

    let mut out = Vec::new();
    for (set, goal, hash, items, pairs) in sets {
        let mut items: Vec<Value> = serde_json::from_str(&items).unwrap_or_default();
        let mut pairs: Vec<Value> = serde_json::from_str(&pairs).unwrap_or_default();
        if items.is_empty() || pairs.is_empty() {
            // Older sets keep their content in the blob only.
            let blob: Value = blob_text(ledger, Some(&hash))
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let list = |k: &str| blob.get(k).and_then(Value::as_array).cloned();
            if items.is_empty() {
                items = list("items").unwrap_or_default();
            }
            if pairs.is_empty() {
                pairs = list("pairs").unwrap_or_default();
            }
        }
        let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        // Id and text, and nothing else.
        let texts: BTreeMap<String, String> = items
            .iter()
            .filter_map(|it| {
                let text = field(it, "text")
                    .or_else(|| blob_text(ledger, field(it, "blob").as_deref()))?;
                Some((field(it, "id")?, text))
            })
            .collect();
        for p in &pairs {
            let Some(pair) = field(p, "id") else { continue };
            if rated.contains(&(set.clone(), pair.clone())) {
                continue;
            }
            let text = |k: &str| field(p, k).and_then(|id| texts.get(&id).cloned());
            let (Some(a), Some(b)) = (text("a"), text("b")) else {
                continue;
            };
            // Fixed by the pair's own name, so rating one pair never flips another.
            let digest = sha256_hex(format!("blind-ab:{set}:{pair}").as_bytes());
            let seed = u64::from_str_radix(&digest[..16], 16).unwrap_or(0x5241_5445);
            let left_is_a = SplitMix64::new(seed).next_u64() & 1 == 0;
            let (left, right) = if left_is_a { (a, b) } else { (b, a) };
            out.push(BlindPair {
                set: set.clone(),
                goal: goal.clone(),
                pair,
                use_kind: field(p, "use_kind")
                    .or_else(|| field(p, "use"))
                    .unwrap_or_else(|| "test".to_string()),
                left,
                right,
                left_is_a,
            });
        }
    }
    Ok(out)
}

fn read_slots(ledger: &Ledger, now: DateTime<Utc>) -> Read<Vec<Slot>> {
    let mut latest: BTreeMap<(String, String), (f64, Option<String>)> = BTreeMap::new();
    let mut stmt = ledger.connection().prepare(
        "SELECT provider, win, used, resets_at FROM quota_sample s WHERE seq = \
         (SELECT MAX(seq) FROM quota_sample WHERE provider = s.provider AND win = s.win)",
    )?;
    let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?))))?;
    for row in rows {
        let (key, sample): ((String, String), (f64, Option<String>)) = row?;
        latest.insert(key, sample);
    }
    let windows = |name: &str, share: f64| -> Vec<Window> {
        let mut out: Vec<Window> = latest
            .iter()
            .filter(|((provider, _), _)| provider == name)
            .map(|((_, win), (used, resets))| {
                let resets_at = resets
                    .as_deref()
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&Utc));
                let sample = WindowSample {
                    provider: name.to_string(),
                    window: win.clone(),
                    used: Some(*used),
                    resets_at,
                    opened_at: None,
                    source: String::new(),
                    leg: None,
                    usable_for_planning: true,
                    observed_at: now,
                };
                let pace = evaluate_window_pace_with_share(&sample, now, share, DEFAULT_BURST_B);
                let expired = resets_at.is_some_and(|t| t <= now);
                Window {
                    name: win.clone(),
                    used: (!expired).then_some(*used),
                    allowed: pace.as_ref().map(|p| p.allowed_limit),
                    rests_until: pace
                        .filter(|p| !p.allowed)
                        .and_then(|p| p.wake_at)
                        .map(now_secs),
                }
            })
            .collect();
        out.sort_by_key(|w| default_window_duration(&w.name));
        out
    };
    Ok(list_effective_provider_slots(ledger)?
        .into_iter()
        .map(|slot| {
            let mut own = windows(&slot.slot_id, slot.share_pct);
            // Old readings name the vendor only. They are those of its first plan, not of others.
            if own.is_empty() && slot.is_default_slot() {
                own = windows(&slot.vendor, slot.share_pct);
            }
            Slot { slot, windows: own }
        })
        .collect())
}

fn read_doctor(ledger: &Ledger) -> Read<Vec<DoctorRow>> {
    let mut recorded: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut stmt = ledger
        .connection()
        .prepare("SELECT key, value FROM state WHERE key LIKE 'doctor:%'")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (key, value) = row?;
        let answer = serde_json::from_str::<Value>(&value)
            .ok()
            .and_then(|v| v.get("answer").and_then(Value::as_str).map(str::to_string));
        let place = key
            .strip_prefix("doctor:")
            .and_then(|rest| rest.split_once(':'));
        if let (Some(answer), Some((item, tool))) = (answer, place) {
            recorded.insert((item.to_string(), tool.to_string()), answer);
        }
    }
    if recorded.is_empty() {
        // Never checked: what can be said without starting any tool.
        let cfg = DoctorConfig {
            allow_live: false,
            search_paths: Vec::new(),
            tool_bins: BTreeMap::new(),
            ..DoctorConfig::default()
        };
        for rec in run_doctor(&cfg, &load_attest_store_from_ledger(ledger)?).records {
            recorded.insert(
                (rec.item, rec.tool.as_str().to_string()),
                rec.answer.as_str().to_string(),
            );
        }
    }
    Ok(doctor_rows(&recorded))
}

fn doctor_rows(recorded: &BTreeMap<(String, String), String>) -> Vec<DoctorRow> {
    let row = |spec: &DoctorItemSpec| DoctorRow {
        id: spec.id.to_string(),
        blocking: spec.blocking_m1,
        by_owner: spec.owner_attested,
        summary: spec.summary.to_string(),
        answers: [Provider::Claude, Provider::Codex, Provider::Agy]
            .into_iter()
            .filter(|p| spec.tools.contains(p))
            .map(|p| {
                let answer = recorded.get(&(spec.id.to_string(), p.as_str().to_string()));
                (
                    p.as_str(),
                    answer.cloned().unwrap_or_else(|| "unknown".to_string()),
                )
            })
            .collect(),
    };
    DOCTOR_ITEMS.iter().map(row).collect()
}

fn strip_hard_header(text: &str) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == hx_core::HARD_HEADER_BEGIN {
            inside = true;
            continue;
        }
        if trimmed == hx_core::HARD_HEADER_END {
            inside = false;
            continue;
        }
        if !inside {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

pub fn extract_cited_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find(']') {
            let inside = &after[..close];
            for part in inside.split(',') {
                let tok = part.trim();
                if is_citation_id(tok) && seen.insert(tok.to_string()) {
                    ids.push(tok.to_string());
                }
            }
            rest = &after[close + 1..];
        } else {
            break;
        }
    }
    ids
}

pub(crate) fn is_citation_id(tok: &str) -> bool {
    let Some(pos) = tok.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    if pos == 0 {
        return false;
    }
    let prefix = &tok[..pos];
    let digits = &tok[pos..];
    matches!(
        prefix,
        "v" | "c" | "l" | "q" | "p" | "b" | "x" | "g" | "k" | "m" | "o" | "pr" | "sr" | "a" | "r"
    ) && digits.bytes().all(|b| b.is_ascii_digit())
}
