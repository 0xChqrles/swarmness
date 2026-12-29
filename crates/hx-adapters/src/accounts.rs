//! The owner's accounts: their folders, their limits, and which one the next session uses.
//!
//! hx never sees a sign-in. It gives every account its own folder, starts the tool's own login
//! command there, and asks the tool afterwards whether it worked.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread::sleep;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use fs2::FileExt;
use hx_core::keeper::SessionEnd;
use hx_core::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::adapter::{run_command_with_timeout, talk_in_json, Adapter};
use crate::agy::{AgyAdapter, AgyAdapterConfig};
use crate::claude::{extract_version_token, ClaudeAdapter, ClaudeAdapterConfig};
use crate::codex::{ask_app_server, CodexAdapter, CodexAdapterConfig};
use crate::env::{
    has_browser, is_forbidden_api_key_var, session_vars, AllowListEnvBuilder, EnvConfig,
};
use crate::error::{AdapterError, Result};
use crate::folders::remove_tree_force;
use crate::setup::share_setup;
use crate::stream::Billing;
use crate::types::{
    LimitWhat, NormalEventKind, ParsedStream, ProviderKind, QuotaProbeRow, OF_MODEL, OF_OTHERS,
    PAID_UNSAID, PAID_USAGE, UNNAMED,
};

/// Also the order in which accounts are listed.
pub const VENDORS: [ProviderKind; 3] =
    [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Agy];

/// How long an account rests when nobody said when it opens again (PROPOSED).
pub const REST: TimeDelta = TimeDelta::minutes(10);

/// Why an account rests after a session that failed.
pub const FAILED_LAST: &str = "the last session failed";
/// Why it is closed after one that used it up.
pub const LIMIT_REACHED: &str = "limit reached";

/// An account whose vendor bills what comes after the plan counts as used up with so much of a limit
/// used. PROPOSED.
pub const PLAN_ENDS: f64 = 0.90;
/// Why it is closed then.
pub const STOPPED_EARLY: &str = "little of the plan is left, and what comes after it is billed";
/// Why it is not used while its tool gives no number.
pub const NO_NUMBER: &str = "paid usage is on, and it is not known how much is left";
/// Why it is closed after a session that the plan did not cover.
pub const BILLED: &str = "usage beyond the plan was billed";

/// How long a tool may take to answer a question about itself, and then to end.
const ANSWER: Duration = Duration::from_secs(30);
const END: Duration = Duration::from_secs(2);

/// How long what runs on an account that is removed may take to end, in all goals together.
const THEIR_END: Duration = Duration::from_secs(120);
const QUIET: Duration = Duration::from_secs(1);

/// From this part on a window counts as used up; the vendors round.
const USED_UP: f64 = 0.995;

/// `accounts/<id>.json`. Several sessions and several goals use an account at the same time, so it is
/// only changed under the lock of [`locked`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub vendor: ProviderKind,
    pub signed_in: bool,
    /// When the owner signed in here last. A session from before then says nothing about it.
    #[serde(default)]
    pub signed_in_at: Option<DateTime<Utc>>,
    /// When its tool said last that it is signed out: a session of it, or the answer to the question
    /// that follows. A tool without a connection says so too, so it is asked again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_out_at: Option<DateTime<Utc>>,
    /// The sign-in that the tool has on this computer anyway. hx names no folder to the tool then: to
    /// name the usual one is not the same.
    #[serde(default)]
    pub already_here: bool,
    /// Whether hx may use it: the owner's choice.
    #[serde(default = "yes")]
    pub selected: bool,
    /// It was taken out of use, and what runs on it, in any goal, ends at once.
    #[serde(default)]
    pub stop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removal: Option<Removal>,
    /// What the owner calls it. `None`: nothing. An empty one was taken away, and is still to be
    /// forgotten in [`Names`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub limits: Limits,
}

/// How far an account is on its way out. An hx from before does not know this: to it such an account
/// is not selected and signed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    /// It is not used any more, and its tool may still be signed in.
    Begun,
    /// Only its record is left. Its number is free, and the next account of the vendor takes it.
    Done,
}

/// Every account of an earlier hx was in use.
fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// The limits of the plan: [`FIVE_HOURS`], [`WEEK`], or another in the words of the tool.
    #[serde(default)]
    pub windows: BTreeMap<String, Window>,
    /// In `agy` the models of other vendors have limits of their own, by the same names. They say
    /// nothing about the account: only the keeper reads them.
    #[serde(default)]
    pub others: BTreeMap<String, Window>,
    /// A whole answer of the tool gave the week of the plan, and named no 5 hours. An hx from
    /// before does not know this, and drops it when it notes something.
    #[serde(default)]
    pub no_five_hours: bool,
    /// The used part of the fullest of them. An hx from before 2026-12-27 knows only this one, and
    /// drops `windows` when it notes something.
    pub used: Option<f64>,
    /// When that one starts again.
    pub resets_at: Option<DateTime<Utc>>,
    pub last_start: Option<DateTime<Utc>>,
    /// When the tool was last asked about its limits.
    #[serde(default)]
    pub read_at: Option<DateTime<Utc>>,
    /// When a session last said how much is used, on an account with paid usage. A reading that began
    /// before that is older.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said_at: Option<DateTime<Utc>>,
    /// The vendor would bill usage beyond the plan. An hx from before does not use the account at all
    /// then.
    #[serde(default)]
    pub is_paid: bool,
    /// By model as it was named; `""` when none was named. A failure of a session with an effort
    /// closes only `MODEL@EFFORT`: it may be the effort that the tool did not take. One that begins with
    /// [`OF_MODEL`] is for every model that this name fits.
    pub closed: BTreeMap<String, Closed>,
}

pub const FIVE_HOURS: &str = "five_hour";
pub const WEEK: &str = "week";

/// How much of a limit is used, and when it starts again.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// From 0.0 to 1.0.
    pub used: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

impl Window {
    /// After its reset the last reading says nothing any more.
    fn holds(&self, now: DateTime<Utc>) -> bool {
        self.resets_at.is_none_or(|t| t > now)
    }
}

/// How many percent are left, for everybody who reads it: a little used is 99, and a little left is 1.
pub fn percent_left(used: f64) -> u32 {
    match used {
        used if used <= 0.0 => 100,
        used if used >= 1.0 => 0,
        used => (((1.0 - used) * 100.0).round() as u32).clamp(1, 99),
    }
}

impl Limits {
    /// What is known now, by the name of the limit; `""` when only the fullest was noted.
    pub fn known(&self, now: DateTime<Utc>) -> Vec<(&str, Window)> {
        let resets_at = self.resets_at;
        let fullest = self.used.map(|used| ("", Window { used, resets_at }));
        let fullest = fullest.filter(|_| self.windows.is_empty());
        let windows = self.windows.iter().map(|(name, w)| (name.as_str(), *w));
        let all = windows.chain(fullest);
        all.filter(|(_, w)| w.holds(now)).collect()
    }

    pub fn of_others(&self, now: DateTime<Utc>) -> Vec<(&str, Window)> {
        let all = self.others.iter().map(|(name, w)| (name.as_str(), *w));
        all.filter(|(_, w)| w.holds(now)).collect()
    }

    pub fn fullest(&self, now: DateTime<Utc>) -> Option<(&str, Window)> {
        let known = self.known(now).into_iter();
        known.max_by(|(_, x), (_, y)| x.used.total_cmp(&y.used))
    }

    /// The limits that count for every model, also after their reset. For Claude any other name is that
    /// of a single model.
    fn of_plan(&self, vendor: ProviderKind) -> Vec<Window> {
        let counts = |name: &str| {
            vendor != ProviderKind::Claude || [FIVE_HOURS, WEEK].contains(&name_of_window(name))
        };
        let named = self.windows.iter().filter(|(name, _)| counts(name));
        let resets_at = self.resets_at;
        let fullest = self.used.map(|used| Window { used, resets_at });
        let fullest = fullest.filter(|_| self.windows.is_empty());
        named.map(|(_, w)| *w).chain(fullest).collect()
    }

    /// Whether the plan has 5 hours at all. Only a whole answer with a number for the week, and with
    /// nothing else of the plan, says that it has none: a limit by another name could be the 5 hours.
    /// 5 hours without a number, or that are over, are there.
    fn note_plan(&mut self, seen: &[QuotaProbeRow], is_all: bool) {
        let beside = [PAID_USAGE, PAID_UNSAID, OF_OTHERS, OF_MODEL];
        let of_plan = |row: &&QuotaProbeRow| !beside.iter().any(|b| row.window.starts_with(b));
        let of_plan: Vec<_> = seen.iter().filter(of_plan).collect();
        let is = |row: &QuotaProbeRow, name| name_of_window(&row.window) == name;
        if of_plan.iter().any(|row| is(row, FIVE_HOURS)) {
            self.no_five_hours = false;
        } else if is_all
            && of_plan.iter().all(|row| is(row, WEEK))
            && of_plan.iter().any(|row| row.used_fraction.is_some())
        {
            self.no_five_hours = true;
        }
    }

    /// Notes what a tool said: `is_all` when it was about every limit. No reading, no change.
    fn note(&mut self, seen: Windows, is_all: bool, now: DateTime<Utc>) {
        if seen.is_empty() {
            return;
        }
        if is_all {
            self.windows.clear();
        }
        self.windows.extend(seen);
        self.windows.retain(|_, w| w.holds(now));
        if let Some((_, w)) = self.fullest(now) {
            (self.used, self.resets_at) = (Some(w.used), w.resets_at);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub until: DateTime<Utc>,
    pub why: String,
}

impl Closed {
    /// Whether it is about usage that is billed.
    fn is_billing(&self) -> bool {
        [STOPPED_EARLY, BILLED].contains(&&*self.why)
    }
}

impl Account {
    /// `Claude work`, when the owner gave it a name.
    pub fn full_name(&self) -> Option<String> {
        let name = self.name.as_deref().filter(|name| !name.is_empty())?;
        Some(format!("{} {name}", shown(self.vendor)))
    }

    /// Why nothing may run on an account whose vendor bills what comes after the plan, and until when: so
    /// little of the plan is left, or nobody knows how much. Without the time of a reset the tool is
    /// asked again after a rest.
    pub fn outside_plan(&self, now: DateTime<Utc>) -> Option<Closed> {
        if !self.limits.is_paid {
            return None;
        }
        let rested = self.limits.read_at.map_or(now, |at| at.min(now) + REST);
        let all = self.limits.of_plan(self.vendor);
        let full = all.iter().filter(|w| w.used >= PLAN_ENDS && w.holds(now));
        let (until, why) = match full.map(|w| w.resets_at.unwrap_or(rested)).max() {
            Some(until) => (until, STOPPED_EARLY),
            None if all.is_empty() => (rested, NO_NUMBER),
            None => return None,
        };
        let why = why.to_string();
        Some(Closed { until, why })
    }

    /// The same for a session with that model, which can be closed alone. Whichever lasts longest, and of
    /// two that end together the one that was billed.
    pub fn beyond_plan(&self, model: &str, now: DateTime<Utc>) -> Option<Closed> {
        // `Big 5` and `claude-big-5`, or only `big`.
        let plain = |name: &str| {
            let letters = name.chars().filter(|c| c.is_alphanumeric());
            letters.collect::<String>().to_lowercase()
        };
        let asked = plain(model);
        let fits = |of: String| !asked.is_empty() && (asked.contains(&of) || of.contains(&asked));
        let is_for = |name: &str| match name.strip_prefix(OF_MODEL) {
            Some(of) => fits(plain(of)),
            None => name == model,
        };
        let closed = self.limits.closed.iter();
        let closed = closed.filter(|(name, c)| is_for(name) && c.until > now && c.is_billing());
        let closed = closed.map(|(_, c)| c.clone());
        let all = closed.chain(self.outside_plan(now));
        all.max_by_key(|c| (c.until, c.why == BILLED))
    }

    /// Paid usage is on, and nobody knows what is left of the plan.
    fn is_unknown(&self) -> bool {
        self.limits.is_paid && self.limits.of_plan(self.vendor).is_empty()
    }

    fn closed(&self, model: &str, now: DateTime<Utc>) -> Option<&Closed> {
        self.limits.closed.get(model).filter(|c| c.until > now)
    }

    /// As a whole, for a model, and for the effort if one is named: whichever lasts longest.
    fn closed_for(&self, want: Option<&Want>, now: DateTime<Utc>) -> Option<Closed> {
        let model = want.and_then(|w| w.model.as_deref()).unwrap_or("");
        let effort = want.and_then(|w| w.effort.as_deref());
        let with_effort = effort.and_then(|e| self.closed(&format!("{model}@{e}"), now));
        self.closed(model, now)
            .into_iter()
            .chain(with_effort)
            .cloned()
            .chain(self.beyond_plan(model, now).filter(|c| c.until > now))
            .max_by_key(|c| c.until)
    }

    /// A longer time that is known already stays.
    fn close(&mut self, model: &str, until: DateTime<Utc>, why: &str, now: DateTime<Utc>) {
        if self.closed(model, now).is_none_or(|c| c.until < until) {
            let why = why.to_string();
            let closed = Closed { until, why };
            self.limits.closed.insert(model.to_string(), closed);
        }
    }

    /// Whether the tool has to be asked about its limits before a session starts.
    pub fn is_unread(&self, now: DateTime<Utc>) -> bool {
        self.is_older(REST, now)
    }

    /// Whether the last reading is as old as that. One from the future is not known to be younger: the
    /// clock was wrong then. Another engine can be a little ahead.
    pub fn is_older(&self, than: TimeDelta, now: DateTime<Utc>) -> bool {
        let age = self.limits.read_at.map(|at| now - at);
        age.is_none_or(|age| age >= than || age < -TimeDelta::minutes(1))
    }

    /// Whether its tool has to be asked if it is signed in after all.
    pub fn may_be_back(&self, now: DateTime<Utc>) -> bool {
        let has_rested = self.signed_out_at.is_none_or(|at| at + REST <= now);
        !self.signed_in && self.removal.is_none() && has_rested
    }

    /// Notes what the tool answered then. The owner may have signed in or removed it meanwhile.
    pub fn note_sign_in(&mut self, is_signed_in: bool, now: DateTime<Utc>) {
        if self.may_be_back(now) {
            self.signed_in = is_signed_in;
            self.signed_out_at = (!is_signed_in).then_some(now);
        }
    }

    fn used(&self, now: DateTime<Utc>) -> f64 {
        self.limits.fullest(now).map_or(0.0, |(_, w)| w.used)
    }
}

/// What a session is asked to be: a vendor or one account, with a model and an effort if they were
/// named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub vendor: ProviderKind,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Want {
    /// `claude` or `claude-2`, with `/NAME` for a model and `@EFFORT` at the end.
    pub fn read(words: &str) -> Option<Self> {
        let (words, effort) = match words.rsplit_once('@') {
            Some((words, effort)) => (words, Some(effort)),
            None => (words, None),
        };
        let is_word = |e: &str| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric());
        if !effort.is_none_or(is_word) {
            return None;
        }
        let (who, model) = match words.split_once('/') {
            Some((who, model)) => (who, Some(model)),
            None => (words, None),
        };
        if model.is_some_and(|m| m.is_empty() || m.starts_with('-')) {
            return None;
        }
        let vendor = VENDORS.into_iter().find(|v| v.as_str() == who);
        Some(Self {
            vendor: vendor.or_else(|| place(who).map(|(vendor, _)| VENDORS[vendor]))?,
            account: vendor.is_none().then(|| who.to_string()),
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
        })
    }

    /// The words that [`Want::read`] reads.
    pub fn words(&self) -> String {
        let mut words = match &self.account {
            Some(account) => account.clone(),
            None => self.vendor.to_string(),
        };
        for (sign, part) in [('/', &self.model), ('@', &self.effort)] {
            if let Some(part) = part {
                words.push(sign);
                words += part;
            }
        }
        words
    }

    /// Whether the account `id` is one of those that are asked for.
    pub fn fits(&self, id: &str) -> bool {
        match &self.account {
            Some(account) => account == id,
            None => is_account_of(self.vendor, id),
        }
    }

    /// Whether one of those accounts is usable, now or when a limit ends. Else nothing changes
    /// before the owner does something.
    pub fn can_be_met(&self, all: &[Account]) -> bool {
        all.iter().any(|a| self.fits(&a.id) && a.signed_in)
    }

    /// The same, but not when all that could come is a number that a tool may never give.
    pub fn will_be_met(&self, all: &[Account]) -> bool {
        let known: Vec<_> = all.iter().filter(|a| !a.is_unknown()).cloned().collect();
        self.can_be_met(&known)
    }
}

/// How hard a session thinks when nobody said it. Left alone, these tools take `low` or `medium` for
/// many models. A model without this level gets the nearest one below it from its tool. In `agy` the
/// effort can be a part of the model's name.
pub fn usual_effort(vendor: ProviderKind) -> Option<&'static str> {
    match vendor {
        ProviderKind::Claude | ProviderKind::Codex => Some("high"),
        ProviderKind::Agy => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Use(String),
    Wait {
        until: Option<DateTime<Utc>>,
        why: String,
    },
    Never(String),
}

/// Of the open accounts the one with the fewest sessions in `running`, then the lowest used part, then
/// the longest rest.
pub fn pick(
    all: &[Account],
    running: &BTreeMap<String, usize>,
    want: Option<&Want>,
    now: DateTime<Utc>,
) -> Pick {
    let suited: Vec<&Account> = all
        .iter()
        .filter(|a| want.is_none_or(|w| w.fits(&a.id)))
        .collect();
    let Some(first) = suited.first() else {
        return Pick::Never(match want {
            Some(Want {
                account: Some(id), ..
            }) => format!("there is no account {id} that the owner selected"),
            Some(w) => format!("no account of {} is selected", w.vendor),
            None => "no account is selected".to_string(),
        });
    };
    let wait = |until, why: &str| Pick::Wait {
        until,
        why: why.to_string(),
    };

    let signed_in: Vec<&Account> = suited.iter().copied().filter(|a| a.signed_in).collect();
    if signed_in.is_empty() {
        return wait(None, &format!("{} is signed out", first.id));
    }
    let sessions = |a: &Account| running.get(&a.id).copied().unwrap_or_default();
    let open = signed_in
        .iter()
        .filter(|a| a.closed_for(want, now).is_none());
    let next = open.min_by(|a, b| {
        sessions(a)
            .cmp(&sessions(b))
            .then(a.used(now).total_cmp(&b.used(now)))
            .then(a.limits.last_start.cmp(&b.limits.last_start))
    });
    if let Some(next) = next {
        return Pick::Use(next.id.clone());
    }
    let closed = signed_in.iter().filter_map(|a| a.closed_for(want, now));
    let next = closed.min_by_key(|c| c.until);
    let until = next.as_ref().map(|c| c.until);
    wait(until, next.as_ref().map_or("", |c| &c.why))
}

type Windows = BTreeMap<String, Window>;

/// The same limit has other names in other answers of a tool. One for a single model, such as
/// `seven_day_opus`, is another limit and keeps its name.
fn name_of_window(name: &str) -> &str {
    match name {
        "week" | "weekly" | "weekly_all" | "seven_day" | "7d" => WEEK,
        "five_hour" | "5h" | "session" => FIVE_HOURS,
        name => name,
    }
}

/// Those of the account, and those of the models of other vendors in it. Later readings of a window
/// replace earlier ones.
fn windows(seen: &[QuotaProbeRow], now: DateTime<Utc>) -> (Windows, Windows) {
    let (mut own, mut others) = (Windows::new(), Windows::new());
    for row in seen {
        let (Some(used), resets_at) = (row.used_fraction, row.resets_at) else {
            continue;
        };
        let (all, name) = match row.window.strip_prefix(OF_OTHERS) {
            Some(name) => (&mut others, name),
            None => (&mut own, row.window.as_str()),
        };
        let window = Window { used, resets_at };
        if window.holds(now) {
            all.insert(name_of_window(name).to_string(), window);
        }
    }
    (own, others)
}

/// Notes what the tool answered when it was asked about its limits, `now` being when it was asked.
pub fn note_limits(a: &mut Account, answer: &[QuotaProbeRow], now: DateTime<Utc>) {
    let says = |what: &str| answer.iter().any(|row| row.window == what);
    // What a session said meanwhile is newer. A time far ahead is that of a clock that was wrong.
    let is_meanwhile = |at: DateTime<Utc>| at > now && at < now + TimeDelta::minutes(1);
    let is_late = a.limits.said_at.is_some_and(is_meanwhile);
    let is_paid = says(PAID_USAGE) || (a.limits.is_paid && (is_late || says(PAID_UNSAID)));
    a.limits.is_paid = is_paid;
    a.limits.note_plan(answer, true);
    let mut answer = answer.to_vec();
    if is_paid {
        // A limit that the tool names now is not over, whatever this clock says.
        let resets = answer.iter_mut().map(|row| &mut row.resets_at);
        resets.for_each(|at| *at = at.filter(|at| *at > now));
    }
    let (mut own, others) = windows(&answer, now);
    if !others.is_empty() {
        a.limits.others = others;
    }
    a.note_models(&answer, now);
    if is_late {
        for (name, said) in &a.limits.windows {
            let read = own.entry(name.clone()).or_insert(*said);
            if said.used > read.used {
                *read = *said;
            }
        }
    }
    // One without a number can be as good as used up.
    let lacks = |row: &QuotaProbeRow| {
        let name = name_of_window(&row.window);
        let counts =
            a.vendor != ProviderKind::Claude || [FIVE_HOURS, WEEK, UNNAMED].contains(&name);
        let is_limit = ![PAID_USAGE, PAID_UNSAID].contains(&name) && !name.starts_with(OF_MODEL);
        row.used_fraction.is_none() && counts && is_limit
    };
    let is_unknown = own.is_empty() || answer.iter().any(lacks);
    if is_paid && is_unknown && own.values().all(|w| w.used < PLAN_ENDS) {
        return note_no_answer(a, now);
    }
    a.limits.note(own, true, now);
    if is_late {
        return;
    }
    let is_first = a.limits.read_at.replace(now).is_none();
    // Only now it is known that a session was billed because the plan was used up, and not its model.
    let full = a.outside_plan(now).filter(|_| is_first);
    if let Some(full) = full {
        let billed = a.limits.closed.values_mut().filter(|c| c.why == BILLED);
        billed.for_each(|c| c.until = c.until.min(full.until));
    }
}

impl Account {
    /// Closes the models whose own limit is as good as used up, where what comes after it is billed.
    fn note_models(&mut self, answer: &[QuotaProbeRow], now: DateTime<Utc>) {
        let is_paid = self.limits.is_paid;
        // With paid usage off they are used to their end.
        let stays = |name: &String, c: &mut Closed| {
            !name.starts_with(OF_MODEL) && (is_paid || c.why != STOPPED_EARLY)
        };
        self.limits.closed.retain(stays);
        let is_full = |row: &&QuotaProbeRow| row.used_fraction.is_some_and(|u| u >= PLAN_ENDS);
        let full = answer.iter().filter(is_full).filter(|_| is_paid);
        for row in full.filter(|row| row.window.starts_with(OF_MODEL)) {
            let until = row.resets_at.unwrap_or(now + REST);
            self.close(&row.window, until, STOPPED_EARLY, now);
        }
    }
}

/// Notes that the tool gave no number. Where usage beyond the plan is billed an old one does not count
/// any more then: nobody knows what is left.
pub fn note_no_answer(a: &mut Account, now: DateTime<Utc>) {
    if a.limits.is_paid && a.is_unread(now) {
        a.limits.windows.clear();
        (a.limits.used, a.limits.resets_at) = (None, None);
        a.limits.read_at = Some(now);
    }
}

/// Notes what a line of a session says about usage that is billed, and `true` when that session has to
/// end: it is billed already, or the limit of its model is as good as used up. What it says about the
/// whole plan is noted like a reading ([`Account::outside_plan`]).
pub fn note_billing(a: &mut Account, model: &str, said: &Billing, now: DateTime<Utc>) -> bool {
    a.limits.is_paid |= said.is_on;
    if !a.limits.is_paid {
        return false;
    }
    // One line does not name every limit, and a plan that is used up need not be in it: the tool is
    // asked before anything else starts.
    if said.is_used || a.is_unknown() {
        a.limits.read_at = None;
    }
    a.limits.said_at = Some(now);
    let is_of_plan = |row: &&QuotaProbeRow| [FIVE_HOURS, WEEK].contains(&&*row.window);
    let of_plan: Vec<_> = said.limits.iter().filter(is_of_plan).cloned().collect();
    a.limits.note(windows(&of_plan, now).0, false, now);

    let is_full = |row: &&QuotaProbeRow| row.used_fraction.is_some_and(|used| used >= PLAN_ENDS);
    let full = said.limits.iter().filter(is_full);
    let is_over = full.clone().any(|row| !is_of_plan(&row));
    if !said.is_used && !is_over {
        return false;
    }
    let known = a.limits.windows.values();
    let known_full = known.clone().filter(|w| w.used >= PLAN_ENDS);
    let mut resets: Vec<_> = full.filter_map(|row| row.resets_at).collect();
    resets.extend(known_full.filter_map(|w| w.resets_at));
    if resets.is_empty() {
        // What is billed although there is room is not in the plan: then the last reset that is known.
        resets.extend(said.limits.iter().filter_map(|row| row.resets_at));
        resets.extend(known.filter_map(|w| w.resets_at));
    }
    let until = resets.into_iter().max().filter(|t| *t > now);
    let until = until.unwrap_or(now + REST);
    if said.is_used {
        // Whatever closed it before: the sessions of every goal end by this word.
        let before = a.closed(model, now).map(|c| c.until);
        let until = before.map_or(until, |before| before.max(until));
        let why = BILLED.to_string();
        let closed = Closed { until, why };
        a.limits.closed.insert(model.to_string(), closed);
    } else {
        a.close(model, until, STOPPED_EARLY, now);
    }
    true
}

/// What a session that ended says about its account. `model` as it was named, `""` for none.
pub fn after(
    a: &mut Account,
    model: &str,
    end: SessionEnd,
    resets_at: Option<DateTime<Utc>>,
    seen: &[QuotaProbeRow],
    now: DateTime<Utc>,
) {
    a.limits.note_plan(seen, false);
    let (windows, _) = windows(seen, now);
    // With paid usage each line was noted when it came: here it could take the place of a newer reading.
    if !a.limits.is_paid {
        a.limits.note(windows.clone(), false, now);
    }

    a.limits.closed.retain(|_, c| c.until > now);
    let why = match end {
        SessionEnd::Limit => LIMIT_REACHED,
        SessionEnd::Throttle => "too many requests",
        SessionEnd::Failed => FAILED_LAST,
        SessionEnd::SignedOut => {
            (a.signed_in, a.signed_out_at) = (false, Some(now));
            return;
        }
        SessionEnd::Ended
        | SessionEnd::Silent
        | SessionEnd::Stopped
        | SessionEnd::Interrupted
        | SessionEnd::Lost => return,
    };
    let full = windows.values().filter(|w| w.used >= USED_UP);
    let full = full.filter_map(|w| w.resets_at).max();
    let reset = match a.vendor {
        // It says how long the limit of this model lasts, and the readings may be of other models.
        ProviderKind::Agy => resets_at.or(full),
        // A reading of a full window is exact; the time in these words is a clock without a date.
        _ => full.or(resets_at),
    };
    let reset = reset.filter(|t| end == SessionEnd::Limit && *t > now);
    // Another session on this account may know better how long it lasts.
    a.close(model, reset.unwrap_or(now + REST), why, now);
}

/// How a session ended, when its limit resets, and the tool's own words.
///
/// `classify` is not used: it hides a limit behind one refused tool call.
pub fn how_it_ended(
    parsed: &ParsedStream,
    stderr: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
) -> (SessionEnd, Option<DateTime<Utc>>, Option<String>) {
    let events = || parsed.events.iter().map(|e| &e.kind);
    let last_text = events().rposition(|e| matches!(e, NormalEventKind::Text { .. }));
    let last_end_is_error = events().rev().find_map(|e| match e {
        NormalEventKind::End { is_error, .. } => Some(*is_error),
        _ => None,
    });
    let ended_well = exit_code == Some(0) && signal.is_none() && last_end_is_error != Some(true);
    // A complaint without a place in the stream, in a session that answered and ended well, is
    // something the tool got over.
    let got_over = ended_well && last_text.is_some();

    if let Some(words) = parsed.auth_error.as_ref().filter(|_| !got_over) {
        return (SessionEnd::SignedOut, None, Some(shortened(words)));
    }

    // After a limit the model may go on: only what comes after its last text ended the session.
    let limits: Vec<_> = events()
        .skip(last_text.map_or(0, |n| n + 1))
        .filter_map(|e| match e {
            NormalEventKind::Limit {
                what,
                resets_at,
                raw_text,
                ..
            } => Some((*what, *resets_at, raw_text)),
            _ => None,
        })
        .collect();
    let plan_limits: Vec<_> = limits
        .iter()
        .filter(|(what, ..)| *what == LimitWhat::Quota)
        .collect();
    if let Some((_, _, words)) = plan_limits.last() {
        let times = || plan_limits.iter().filter_map(|(_, reset, _)| *reset);
        // A time that the tool sent as data is exact; the one in its words is a clock without a date.
        let exact =
            times().filter(|t| parsed.quota_samples.iter().any(|s| s.resets_at == Some(*t)));
        let reset = exact.max().or(times().max());
        return (SessionEnd::Limit, reset, Some(shortened(words)));
    }
    if let Some((_, _, words)) = limits
        .iter()
        .rfind(|(.., words)| !(got_over && stderr.contains(words.as_str())))
    {
        return (SessionEnd::Throttle, None, Some(shortened(words)));
    }

    if ended_well {
        return (SessionEnd::Ended, None, None);
    }
    let last_line = || stderr.lines().rev().map(str::trim).find(|l| !l.is_empty());
    let words = parsed.last_error.as_deref().or_else(last_line);
    (SessionEnd::Failed, None, words.map(shortened))
}

/// These words go into a record and on a screen.
fn shortened(words: &str) -> String {
    words.trim().chars().take(500).collect()
}

/// All accounts, also those that are not selected. Claude first, then by number.
pub fn load(root: &Path) -> Result<Vec<Account>> {
    let mut all = on_record(root)?;
    all.retain(|a| a.removal != Some(Removal::Done));
    Ok(all)
}

/// The same with those that were removed.
fn on_record(root: &Path) -> Result<Vec<Account>> {
    let entries = match fs::read_dir(root.join("accounts")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let id = name.to_str().and_then(|n| n.strip_suffix(".json"));
        if let Some((id, order)) = id.and_then(|id| Some((id, place(id)?))) {
            found.push((order, read_account(root, id)?));
        }
    }
    found.sort_by_key(|(order, _)| *order);
    Ok(found.into_iter().map(|(_, account)| account).collect())
}

fn read_account(root: &Path, id: &str) -> Result<Account> {
    let file = account_folder(root, id).with_extension("json");
    let account: Account = serde_json::from_slice(&fs::read(&file)?)?;
    if account.id != id || !is_account_of(account.vendor, id) {
        return Err(AdapterError::InvalidConfig(format!(
            "{} holds the account {}",
            file.display(),
            account.id
        )));
    }
    Ok(account)
}

/// One that is not on its way out.
fn present_account(root: &Path, id: &str) -> Result<Account> {
    let account = read_account(root, id)?;
    match account.removal {
        None => Ok(account),
        Some(_) => Err(AdapterError::Plain("That account was removed.".to_string())),
    }
}

/// Runs `change` alone, over all goals: between a reading and the writing after it nobody else writes.
fn locked<T>(root: &Path, change: impl FnOnce() -> Result<T>) -> Result<T> {
    let accounts = root.join("accounts");
    make_folder(&accounts)?;
    let lock = File::create(accounts.join(".lock"))?;
    lock.lock_exclusive()?;
    let done = change();
    // Closing the file is not enough: a program that is being started at this moment has it too.
    let _ = FileExt::unlock(&lock);
    done
}

fn write_account(root: &Path, a: &Account) -> Result<()> {
    write_json(&account_folder(root, &a.id).with_extension("json"), a)
}

fn write_json(file: &Path, content: &impl Serialize) -> Result<()> {
    let new = file.with_extension("json.new");
    fs::write(&new, serde_json::to_vec_pretty(content)?)?;
    Ok(fs::rename(&new, file)?)
}

fn account_folder(root: &Path, id: &str) -> PathBuf {
    root.join("accounts").join(id)
}

/// `claude-2` is the vendor's place in `VENDORS` and 2. Ids become file names: nothing else passes.
pub fn place(id: &str) -> Option<(usize, u32)> {
    let (vendor, number) = id.split_once('-')?;
    let place = VENDORS.iter().position(|v| v.as_str() == vendor)?;
    let number = number.parse().ok()?;
    (id == format!("{vendor}-{number}")).then_some((place, number))
}

fn is_account_of(vendor: ProviderKind, id: &str) -> bool {
    place(id).is_some_and(|(at, _)| VENDORS[at] == vendor)
}

/// The names that the owner reads.
pub fn shown(vendor: ProviderKind) -> &'static str {
    match vendor {
        ProviderKind::Claude => "Claude",
        ProviderKind::Codex => "ChatGPT",
        ProviderKind::Agy => "Antigravity",
    }
}

/// A sign-in under way: the caller runs `login` in the owner's terminal, then calls `finish`.
pub struct Connecting {
    pub login: Command,
    account: Account,
    /// Not to an account that is there.
    is_new: bool,
    tool: PathBuf,
    root: PathBuf,
    held: Held,
}

/// While somebody holds a number no new account gets it. It is free again however they end.
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // As in [`locked`]: closing it is not enough.
        let _ = FileExt::unlock(&self.0);
    }
}

/// `None` when somebody else holds it. Several can only when all of them share it.
fn hold(root: &Path, id: &str, is_shared: bool) -> Result<Option<Held>> {
    let file = File::create(root.join("accounts").join(format!(".{id}.lock")))?;
    let held = match is_shared {
        true => FileExt::try_lock_shared(&file),
        false => FileExt::try_lock_exclusive(&file),
    };
    match held {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        held => Ok(held.map(|()| Some(Held(file)))?),
    }
}

/// Notes the sign-ins that the tools have on this computer anyway, one at most for each tool, so that the
/// owner finds them in the list. None is used before they select it.
pub fn find_present(root: &Path) -> Result<()> {
    let known = load(root)?;
    let is_known = |vendor| known.iter().any(|a| a.vendor == vendor && a.already_here);
    let found = std::thread::scope(|all| {
        let asked: Vec<_> = VENDORS
            .into_iter()
            .filter(|vendor| !is_known(*vendor))
            .filter_map(|vendor| Some((vendor, tool_path(vendor)?)))
            .map(|(vendor, tool)| all.spawn(move || is_here(&tool, vendor).then_some(vendor)))
            .collect();
        let answers = asked.into_iter().filter_map(|asked| asked.join().ok());
        answers.flatten().collect::<Vec<_>>()
    });
    if found.is_empty() {
        return Ok(());
    }
    locked(root, || {
        // Another window may have found the same.
        let known = load(root)?;
        for vendor in found {
            if !known.iter().any(|a| a.vendor == vendor && a.already_here) {
                let (id, _held) = free_number(root, vendor, |id| {
                    // An hx from before that is signing in there holds nothing.
                    !account_folder(root, id).exists()
                })?;
                write_account(root, &present(id, vendor))?;
            }
        }
        Ok(())
    })
}

fn new_account(id: String, vendor: ProviderKind) -> Account {
    Account {
        id,
        vendor,
        signed_in: true,
        signed_in_at: None,
        signed_out_at: None,
        already_here: false,
        selected: true,
        stop: false,
        removal: None,
        name: None,
        limits: Limits::default(),
    }
}

fn present(id: String, vendor: ProviderKind) -> Account {
    Account {
        already_here: true,
        selected: false,
        ..new_account(id, vendor)
    }
}

/// Whether a tool is signed in on this computer without hx. One that gives no answer is not.
fn is_here(tool: &Path, vendor: ProviderKind) -> bool {
    let account = present(String::new(), vendor);
    is_signed_in(tool, &account, Path::new("/")).unwrap_or(false)
}

/// Whether hx may use an account from now on. What runs on one that is taken out of use finishes, or
/// ends at once with `stop`.
pub fn select(root: &Path, id: &str, selected: bool, stop: bool) -> Result<()> {
    locked(root, || {
        let account = Account {
            selected,
            stop: stop && !selected,
            ..present_account(root, id)?
        };
        write_account(root, &account)
    })
}

/// What the owner calls an account from now on. An empty name gives its number back.
pub fn rename(root: &Path, id: &str, name: &str) -> Result<()> {
    locked(root, || {
        let account = Account {
            name: Some(name.to_string()),
            ..present_account(root, id)?
        };
        write_account(root, &account)?;
        // Its tool may not say whose it is before it is removed. A name is given all the same when it
        // cannot be remembered.
        let _ = change_remembered(root, id, |one| one.name = name.to_string());
        Ok(())
    })
}

/// Signs an account out with its own tool and forgets it. Before that it is taken out of use, and what
/// runs on it ends in every goal; `is_at_work` says whether something still does. When a step fails
/// the account stays out of use, and the next call begins again.
pub fn remove(root: &Path, id: &str, is_at_work: impl Fn() -> bool) -> Result<()> {
    let plain = |words: &str| AdapterError::Plain(words.to_string());
    let own = account_folder(root, id);
    let (account, _held) = locked(root, || {
        let account = read_account(root, id)?;
        // Two windows may remove it, and the slower one must not find another account there.
        let held = hold(root, id, true)?;
        if account.already_here {
            return Err(plain(
                "The sign-in of this computer can be turned off, not removed.",
            ));
        }
        // A sign-in that was still under way can bring the folder of one that is gone back.
        let is_gone = account.removal == Some(Removal::Done) && !own.exists();
        let account = Account {
            signed_in: false,
            selected: false,
            stop: true,
            removal: Some(if is_gone {
                Removal::Done
            } else {
                Removal::Begun
            }),
            ..account
        };
        write_account(root, &account)?;
        let keeper = keeper_choice(root)?.and_then(|choice| Want::read(&choice.who?));
        if let Some(mut want) = keeper.filter(|w| w.account.as_deref() == Some(id)) {
            // Another account of the same vendor can be that keeper, and no other one.
            want.account = None;
            let choice = KeeperChoice {
                who: Some(want.words()),
                at: Utc::now(),
            };
            write_json(&root.join("keeper.json"), &choice)?;
        }
        Ok((account, held))
    })?;
    if account.removal == Some(Removal::Done) {
        return Ok(());
    }
    let start = Instant::now();
    let mut quiet_since = start;
    // One that was just being started is on record a moment later.
    while quiet_since.elapsed() < QUIET {
        if is_at_work() {
            quiet_since = Instant::now();
        }
        if start.elapsed() > THEIR_END {
            return Err(plain("Its agents have not ended yet."));
        }
        sleep(Duration::from_millis(100));
    }
    if !sign_out(root, &account)? {
        return Err(plain("Its tool could not sign it out."));
    }
    // The id is that of an account, so this is a folder in `accounts/`.
    remove_tree_force(&own)?;
    let left = Account {
        signed_in_at: None,
        removal: Some(Removal::Done),
        name: None,
        limits: Limits::default(),
        ..account
    };
    locked(root, || {
        write_account(root, &left)?;
        // Another account can have the number from now on.
        let _ = change_remembered(root, id, |one| one.id.clear());
        Ok(())
    })
}

/// `true` when the tool is signed out: it says so afterwards, and either its logout went well or its
/// status was a clear no. A tool that is broken gives neither.
fn sign_out(root: &Path, account: &Account) -> Result<bool> {
    let tool = installed(account.vendor)?;
    let folder = account_folder(root, &account.id);
    make_folder(&folder)?;
    let mut logout = Command::new(&tool);
    logout.current_dir(&folder).args(match account.vendor {
        ProviderKind::Claude => ["auth", "logout"].as_slice(),
        ProviderKind::Codex | ProviderKind::Agy => ["logout"].as_slice(),
    });
    // Nothing else in the owner's terminal may lead it to another sign-in.
    let ended = ask_tool(&mut logout, account, &folder);
    let status = ask_status(&tool, account, root)?;
    let went_well = ended.is_ok_and(|out| out.status.success());
    let json: Option<Value> = serde_json::from_slice(&status.stdout).ok();
    let is_clear = json.is_some_and(|answer| answer["loggedIn"] == false);
    Ok(!says_signed_in(&status) && (went_well || is_clear))
}

/// A call is the owner's yes. `id` is an account that is there; without one a new account is made.
pub fn connect(root: &Path, vendor: ProviderKind, id: Option<&str>) -> Result<Connecting> {
    let tool = installed(vendor)?;
    let is_new = id.is_none();
    let (id, already_here, held) = match id {
        Some(id) if !is_account_of(vendor, id) => {
            return Err(AdapterError::InvalidConfig(format!(
                "{id} is not an account of {vendor}"
            )))
        }
        Some(id) => {
            let already_here = match read_account(root, id) {
                Ok(_) => present_account(root, id)?.already_here,
                Err(_) => false,
            };
            let held = locked(root, || hold(root, id, false))?.ok_or_else(|| {
                let words = "Another window is at this account. Try again in a moment.";
                AdapterError::Plain(words.to_string())
            })?;
            (id.to_string(), already_here, held)
        }
        None => {
            let (id, held) = free_number(root, vendor, |id| clear_left(root, vendor, id))?;
            (id, false, held)
        }
    };
    let account = Account {
        already_here,
        ..new_account(id, vendor)
    };
    let folder = account_folder(root, &account.id);
    make_folder(&folder)?;
    if vendor == ProviderKind::Codex && !already_here {
        // Else the sign-in goes into the keychain, where all accounts are together.
        let config = folder.join("config.toml");
        if !config.exists() {
            fs::write(config, "cli_auth_credentials_store = \"file\"\n")?;
        }
    }

    let mut login = own_command(&tool, &account, &folder)?;
    match vendor {
        ProviderKind::Claude => login.args(["auth", "login"]),
        // Its usual sign-in waits for a browser of this computer.
        ProviderKind::Codex if !has_browser() => login.args(["login", "--device-auth"]),
        ProviderKind::Codex | ProviderKind::Agy => login.arg("login"),
    };

    Ok(Connecting {
        login,
        account,
        is_new,
        tool,
        root: root.to_path_buf(),
        held,
    })
}

/// The tool as the owner would start it, without an API key, for this account and no other.
fn own_command(tool: &Path, account: &Account, folder: &Path) -> Result<Command> {
    let mut command = Command::new(tool);
    for (name, _) in env::vars_os() {
        if is_forbidden_api_key_var(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
    command.envs(account_env(account, folder, &real_home()?));
    Ok(command)
}

/// `keeper.json`: who the owner wants as the keeper, in every project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeeperChoice {
    /// As [`Want::read`] reads it. `None`: any account, with the model that its tool is set to.
    pub who: Option<String>,
    /// What a keeper said before this about who comes next does not count.
    pub at: DateTime<Utc>,
}

pub fn keeper_choice(root: &Path) -> Result<Option<KeeperChoice>> {
    match fs::read(root.join("keeper.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        file => Ok(Some(serde_json::from_slice(&file?)?)),
    }
}

pub fn choose_keeper(root: &Path, choice: &KeeperChoice) -> Result<()> {
    locked(root, || write_json(&root.join("keeper.json"), choice))
}

/// A model that a tool offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// What the tool is given.
    pub name: String,
    /// What the owner reads.
    pub shown: String,
    pub efforts: Vec<String>,
}

/// The models that the tool of this account lists: a question to the tool, and no model call.
pub fn models(root: &Path, account: &Account) -> Result<Vec<Model>> {
    let mut ask = Command::new(installed(account.vendor)?);
    // Not in a project: its settings could start programs.
    ask.current_dir("/");
    let folder = account_folder(root, &account.id);
    let mut found = match account.vendor {
        ProviderKind::Claude => {
            ask.args(["-p", "--input-format", "stream-json"]);
            ask.args(["--output-format", "stream-json", "--verbose"]);
            ask.arg("--no-session-persistence");
            as_account(&mut ask, account, &folder)?;
            let hello = json!({"type": "control_request", "request_id": "1",
                "request": {"subtype": "initialize"}});
            let answer = talk_in_json(&mut ask, "claude", ANSWER, END, |talk| {
                talk.send(&hello)?;
                talk.hear(|message| message["type"] == "control_response")
            })?;
            let all = &answer["response"]["response"]["models"];
            read_models(all, "value", |m| &m["supportedEffortLevels"], |e| e)
        }
        ProviderKind::Codex => {
            ask.arg("app-server");
            as_account(&mut ask, account, &folder)?;
            let request = json!({"method": "model/list", "params": {}});
            let answer = ask_app_server(&mut ask, request, ANSWER, END)?;
            let all = &answer["result"]["data"];
            read_models(
                all,
                "model",
                |m| &m["supportedReasoningEfforts"],
                |e| &e["reasoningEffort"],
            )
        }
        ProviderKind::Agy => {
            let answer = ask_tool(ask.arg("models"), account, &folder)?;
            let lines = String::from_utf8_lossy(&answer.stdout).into_owned();
            // Here the effort is a part of the name.
            let models = lines.lines().filter_map(|line| line.split_once('\t'));
            models
                .map(|(name, shown)| Model {
                    name: name.trim().to_string(),
                    shown: shown.trim().to_string(),
                    efforts: Vec::new(),
                })
                .collect()
        }
    };
    // It stands for naming none.
    found.retain(|m| m.name != "default");
    if found.is_empty() {
        let vendor = account.vendor;
        return Err(AdapterError::ProbeFailed(format!(
            "{vendor} listed no model"
        )));
    }
    Ok(found)
}

fn read_models(
    all: &Value,
    name: &str,
    efforts: impl Fn(&Value) -> &Value,
    effort: impl Fn(&Value) -> &Value,
) -> Vec<Model> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let models = list(all).into_iter().filter(|m| m["hidden"] != true);
    models
        .filter_map(|m| {
            let name = m[name].as_str()?.to_string();
            let words = list(efforts(&m));
            let words = words.iter().filter_map(|e| effort(e).as_str());
            Some(Model {
                shown: m["displayName"].as_str().unwrap_or(&name).to_string(),
                efforts: words.map(str::to_string).collect(),
                name,
            })
        })
        .collect()
}

/// The lowest number that no account has and nobody holds, if it is also free by `is_free`.
fn free_number(
    root: &Path,
    vendor: ProviderKind,
    is_free: impl Fn(&str) -> bool,
) -> Result<(String, Held)> {
    make_folder(&root.join("accounts"))?;
    let mut number = 1;
    loop {
        let id = format!("{vendor}-{number}");
        // Held first: what is read then stays as it is.
        let held = hold(root, &id, false)?;
        let has_record = account_folder(root, &id).with_extension("json").exists();
        let is_gone = || read_account(root, &id).is_ok_and(|a| a.removal == Some(Removal::Done));
        if let Some(held) = held.filter(|_| (!has_record || is_gone()) && is_free(&id)) {
            return Ok((id, held));
        }
        number += 1;
    }
}

/// Deletes the folder that a sign-in which was broken off has left at a number without an account.
/// Somebody can be signed in there after all. `false`: it cannot be cleared.
fn clear_left(root: &Path, vendor: ProviderKind, id: &str) -> bool {
    let folder = account_folder(root, id);
    let account = new_account(id.to_string(), vendor);
    !folder.exists()
        || sign_out(root, &account).unwrap_or(false) && remove_tree_force(&folder).is_ok()
}

impl Connecting {
    /// Asks the tool for its status and writes `<id>.json`.
    pub fn finish(self) -> Result<Account> {
        let Self {
            account,
            is_new,
            tool,
            root,
            held: _held,
            ..
        } = self;
        if !is_signed_in(&tool, &account, &root)? {
            if is_new {
                // Else the next one clears it.
                let _ = remove_tree_force(&account_folder(&root, &account.id));
            }
            return Err(AdapterError::Plain(
                "The sign-in did not finish. Enter tries again.".to_string(),
            ));
        }
        let id = account.id.clone();
        let done = locked(&root, || {
            let before = match read_account(&root, &account.id) {
                // The one that had this number before.
                Ok(a) if is_new && a.removal == Some(Removal::Done) => None,
                Ok(_) => Some(present_account(&root, &account.id)?),
                Err(_) => None,
            };
            let account = Account {
                signed_in_at: Some(Utc::now()),
                name: before.as_ref().and_then(|a| a.name.clone()),
                // A new sign-in does not open a limit again.
                limits: before.map(|a| a.limits).unwrap_or_default(),
                ..account
            };
            write_account(&root, &account)?;
            Ok(account)
        });
        // It was removed while the owner signed in: no sign-in stays behind. If that fails it is
        // shown again as one that is not removed yet.
        let left = read_account(&root, &id);
        if left.is_ok_and(|a| a.removal == Some(Removal::Done)) {
            let _ = remove(&root, &id, || false);
        }
        done
    }
}

fn is_signed_in(tool: &Path, account: &Account, root: &Path) -> Result<bool> {
    Ok(says_signed_in(&ask_status(tool, account, root)?))
}

fn ask_status(tool: &Path, account: &Account, root: &Path) -> Result<Output> {
    let mut status = Command::new(tool);
    status.args(match account.vendor {
        ProviderKind::Claude => ["auth", "status", "--json"].as_slice(),
        ProviderKind::Codex => ["login", "status"].as_slice(),
        ProviderKind::Agy => ["login", "--status"].as_slice(),
    });
    ask_tool(&mut status, account, &account_folder(root, &account.id))
}

/// Who is signed in, as the tool says it. The window shows the address to the owner; it is written
/// nowhere.
pub struct Whose {
    pub address: String,
    /// Its id, if the tool names one: an address can have a plan of its own and one of a company.
    organization: Option<String>,
}

pub fn whose(root: &Path, account: &Account) -> Result<Option<Whose>> {
    let tool = installed(account.vendor)?;
    let text = |said: &Value| said.as_str().map(str::to_string);
    let mut organization = None;
    let address = match account.vendor {
        ProviderKind::Claude => {
            let answer = ask_status(&tool, account, root)?;
            let answer: Value = serde_json::from_slice(&answer.stdout)?;
            organization = text(&answer["orgId"]);
            text(&answer["email"])
        }
        ProviderKind::Codex => {
            let mut ask = Command::new(tool);
            ask.arg("app-server").current_dir("/");
            as_account(&mut ask, account, &account_folder(root, &account.id))?;
            let request = json!({"method": "account/read", "params": {"refreshToken": false}});
            let answer = ask_app_server(&mut ask, request, ANSWER, END)?;
            text(&answer["result"]["account"]["email"])
        }
        ProviderKind::Agy => {
            let answer = ask_status(&tool, account, root)?;
            let words = String::from_utf8_lossy(&answer.stdout).into_owned();
            let address = words.split_whitespace().find(|word| word.contains('@'));
            address.map(|word| {
                word.trim_matches(['<', '>', '(', ')', ',', '.'])
                    .to_string()
            })
        }
    };
    Ok(address.map(|address| Whose {
        address,
        organization,
    }))
}

/// `names.json`: what the owner called the accounts, for when one of them is connected again.
#[derive(Default, Serialize, Deserialize)]
struct Names {
    /// Made once for this computer.
    salt: String,
    names: BTreeSet<Remembered>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Remembered {
    /// The fingerprint of who is signed in. Two accounts can have the same one.
    print: String,
    /// The account that has the name. Empty: it was removed.
    id: String,
    name: String,
}

/// Under the lock of [`locked`]. A file that cannot be understood is begun anew: the accounts that are
/// there write their names again.
fn change_names(root: &Path, change: impl FnOnce(&mut Names) -> Result<()>) -> Result<()> {
    let file = root.join("names.json");
    let mut known: Names = match fs::read(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Names::default(),
        read => serde_json::from_slice(&read?).unwrap_or_default(),
    };
    if known.salt.is_empty() {
        let mut random = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        known.salt = sha256_hex(&random);
    }
    let before = known.names.clone();
    change(&mut known)?;
    match known.names == before {
        true => Ok(()),
        false => write_json(&file, &known),
    }
}

/// Changes what is remembered of the account `id`, if something is.
fn change_remembered(root: &Path, id: &str, how: impl Fn(&mut Remembered)) -> Result<()> {
    change_names(root, |known| {
        let all = std::mem::take(&mut known.names).into_iter();
        let all = all.map(|mut one| {
            if one.id == id {
                how(&mut one);
            }
            one
        });
        known.names = all.filter(|one| !one.name.is_empty()).collect();
        Ok(())
    })
}

/// Remembers the name of an account, or forgets the one that was taken away, now that its tool has
/// said whose it is. After a sign-in, `is_new`, one without a name gets back the one that it had. So
/// does one that lost it: an hx from before drops the name when it notes something.
pub fn remember_name(root: &Path, of: &Account, whose: &Whose, is_new: bool) -> Result<()> {
    // It is never removed, and keeps its name on record.
    if of.already_here {
        return Ok(());
    }
    locked(root, || {
        let mut account = read_account(root, &of.id)?;
        // Another one may have the number by now.
        if account.signed_in_at != of.signed_in_at {
            return Ok(());
        }
        change_names(root, |known| {
            let vendor = of.vendor.as_str();
            let who = json!([known.salt, vendor, whose.address, whose.organization]);
            let print = sha256_hex(who.to_string().as_bytes());
            let is_its = |one: &&Remembered| {
                one.print == print && (one.id == of.id || is_new && one.id.is_empty())
            };
            // Its own stands behind one of an account that is gone.
            let before = known.names.iter().rfind(is_its).cloned();
            known.names.retain(|one| one.id != of.id);
            if let Some(before) = &before {
                known.names.remove(before);
            }
            let name = account.name.clone().or(before.map(|before| before.name));
            let name = name.filter(|name| !name.is_empty());
            if account.name != name {
                account.name = name.clone();
                write_account(root, &account)?;
            }
            let id = of.id.clone();
            known
                .names
                .extend(name.map(|name| Remembered { print, id, name }));
            Ok(())
        })
    })
}

/// Asks the tool how much of this account is used, and notes it.
pub fn read_limits(root: &Path, account: &Account) -> Result<()> {
    let tools = RealTools { root: root.into() };
    let now = Utc::now();
    let answer = tools.adapter(account, None)?.probe_quota()?;
    let mut note = |a: &mut Account| note_limits(a, &answer, now);
    tools.change_of(account, &mut note).map(|_| ())
}

/// The exit code first. The answer can name the owner: it goes into no message. Only Claude also answers in JSON.
fn says_signed_in(answer: &Output) -> bool {
    let json: Option<serde_json::Value> = serde_json::from_slice(&answer.stdout).ok();
    answer.status.success() && json.is_none_or(|j| j["loggedIn"] != false)
}

pub fn tool_path(vendor: ProviderKind) -> Option<PathBuf> {
    find_program(vendor.as_str())
}

/// `HX_TOOL_DIR` replaces the search, for the tests.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let folders = env::var_os("HX_TOOL_DIR").unwrap_or_else(|| search_path().into());
    env::split_paths(&folders)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|tool| can_start(tool))
}

/// Whether there is a program that can be started.
pub fn can_start(program: &Path) -> bool {
    fs::metadata(program).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn installed(vendor: ProviderKind) -> Result<PathBuf> {
    tool_path(vendor).ok_or_else(|| {
        AdapterError::Plain(format!(
            "{}'s tool is not installed. Install it, then try again.",
            shown(vendor)
        ))
    })
}

/// The owner's PATH, and the folders where the tools usually are: a program that was not started
/// from a shell does not have them.
fn search_path() -> String {
    let present = env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    let mut folders: Vec<String> = present.split(':').map(String::from).collect();
    let home = env::var("HOME").unwrap_or_default();
    for more in [
        format!("{home}/.local/bin"),
        format!("{home}/.cargo/bin"),
        "/opt/homebrew/bin".to_string(),
    ] {
        if !folders.contains(&more) {
            folders.push(more);
        }
    }
    folders.join(":")
}

fn real_home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| AdapterError::InvalidConfig("HOME is not set".to_string()))
}

/// What a program that hx starts for the owner finds: their own folder and programs, and none of the
/// other variables of the supervisor.
pub fn owner_env() -> Result<EnvConfig> {
    let var = |name: &str, or: &str| env::var(name).unwrap_or_else(|_| or.to_string());
    let user = var("USER", "");
    Ok(EnvConfig {
        path: search_path(),
        home: real_home()?.to_string_lossy().into_owned(),
        logname: user.clone(),
        user,
        // The first is on every Mac, the second on every Linux.
        lang: var(
            "LANG",
            match cfg!(target_os = "macos") {
                true => "en_US.UTF-8",
                false => "C.UTF-8",
            },
        ),
        term: "dumb".to_string(),
        tmpdir: user_temp_dir(),
        session: session_vars(),
    })
}

/// Not the present TMPDIR, which is that of hx itself. Only a Mac has one for each user.
fn user_temp_dir() -> String {
    Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map_or_else(|| "/tmp".to_string(), |dir| dir.trim().to_string())
}

/// What makes the tool use this account and no other.
fn account_env(account: &Account, folder: &Path, home: &Path) -> BTreeMap<String, String> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let own = text(folder);
    let mut vars = BTreeMap::new();
    if account.already_here {
        return vars;
    }
    let mut set = |name: &str, value: String| vars.insert(name.to_string(), value);
    match account.vendor {
        ProviderKind::Claude => {
            set("CLAUDE_CONFIG_DIR", own);
        }
        ProviderKind::Codex => {
            set("CODEX_HOME", own);
        }
        // agy has no variable for its folder, so it gets another home; the build tools and git
        // still need the real one.
        ProviderKind::Agy => {
            set("HOME", own);
            set("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1".to_string());
            for (name, usual) in [
                ("CARGO_HOME", ".cargo"),
                ("RUSTUP_HOME", ".rustup"),
                ("GIT_CONFIG_GLOBAL", ".gitconfig"),
            ] {
                set(name, env::var(name).unwrap_or(text(&home.join(usual))));
            }
        }
    }
    vars
}

/// Gives a command the environment in which its tool uses this account.
fn as_account(command: &mut Command, account: &Account, folder: &Path) -> Result<()> {
    let owner = owner_env()?;
    let mut vars = AllowListEnvBuilder::from_config(&owner);
    vars.extend(account_env(account, folder, Path::new(&owner.home)));
    let vars = vars.build(account.vendor.as_str())?;
    command.env_clear().envs(vars);
    Ok(())
}

/// One short question to a tool, such as its version: no model call.
fn ask_tool(command: &mut Command, account: &Account, folder: &Path) -> Result<Output> {
    let vendor = account.vendor;
    as_account(command, account, folder)?;
    run_command_with_timeout(command, ANSWER, END)
        .map_err(|e| AdapterError::SpawnFailed(format!("{vendor}: {e}")))
}

fn make_folder(folder: &Path) -> Result<()> {
    Ok(DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?)
}

/// The only seam that the tests of the loop replace.
pub trait Tools: Send + Sync {
    /// Every account on record, also those that are off or gone.
    fn all(&self) -> Result<Vec<Account>>;
    /// Those that the owner selected.
    fn accounts(&self) -> Result<Vec<Account>> {
        let mut all = self.all()?;
        all.retain(|a| a.selected && a.removal != Some(Removal::Done));
        Ok(all)
    }
    /// The ids of those on which nothing may run any more.
    fn to_stop(&self) -> Result<Vec<String>> {
        let all = self.all()?.into_iter();
        Ok(all.filter(|a| a.stop).map(|a| a.id).collect())
    }
    fn keeper_choice(&self) -> Result<Option<KeeperChoice>>;
    fn adapter(&self, a: &Account, effort: Option<&str>) -> Result<Box<dyn Adapter>>;
    /// What its tool offers. It can take half a minute to say it.
    fn models(&self, a: &Account) -> Result<Vec<Model>>;
    /// What its tool says about its sign-in: no model call.
    fn is_signed_in(&self, a: &Account) -> Result<bool>;
    /// Changes what is on record of an account, and returns it as it is then.
    fn change(&self, id: &str, how: &mut dyn FnMut(&mut Account)) -> Result<Account>;
    /// The same with what was asked or begun on `of`: nothing changes when the owner has signed in there
    /// since. It can be another account with the same number.
    fn change_of(&self, of: &Account, how: &mut dyn FnMut(&mut Account)) -> Result<Account> {
        self.change(&of.id, &mut |a| {
            if a.signed_in_at == of.signed_in_at {
                how(a);
            }
        })
    }
}

pub struct RealTools {
    pub root: PathBuf,
}

impl Tools for RealTools {
    fn all(&self) -> Result<Vec<Account>> {
        on_record(&self.root)
    }

    fn keeper_choice(&self) -> Result<Option<KeeperChoice>> {
        keeper_choice(&self.root)
    }

    /// Every agent has full access to this computer, as the owner decided.
    fn adapter(&self, a: &Account, effort: Option<&str>) -> Result<Box<dyn Adapter>> {
        let binary_path = installed(a.vendor)?;
        let folder = account_folder(&self.root, &a.id);
        let mut ask = Command::new(&binary_path);
        ask.arg("--version");
        let answer = ask_tool(&mut ask, a, &folder)?;
        if !answer.status.success() {
            return Err(AdapterError::SpawnFailed(format!(
                "{} --version: {}",
                a.vendor,
                String::from_utf8_lossy(&answer.stderr).trim()
            )));
        }
        // The tools update themselves: the version is noted, not demanded.
        let pinned_version = extract_version_token(&String::from_utf8_lossy(&answer.stdout));

        let signed_in = a.signed_in;
        let effort = effort.map(str::to_string);
        let env_config = owner_env()?;
        let home = Path::new(&env_config.home);
        if !a.already_here {
            share_setup(a.vendor, home, &folder);
        }
        let extra_env = account_env(a, &folder, home);
        Ok(match a.vendor {
            ProviderKind::Claude => Box::new(ClaudeAdapter::new(ClaudeAdapterConfig {
                binary_path,
                pinned_version,
                signed_in,
                env_config,
                extra_env,
                disable_web_search: false,
                full_access: true,
                effort,
                ..Default::default()
            })),
            ProviderKind::Codex => Box::new(CodexAdapter::new(CodexAdapterConfig {
                binary_path,
                pinned_version,
                signed_in,
                env_config,
                extra_env,
                disable_web_search: false,
                full_access: true,
                effort,
                read_paid_usage: true,
                ..Default::default()
            })),
            ProviderKind::Agy => Box::new(AgyAdapter::new(AgyAdapterConfig {
                binary_path,
                pinned_version,
                signed_in,
                env_config,
                extra_env,
                use_no_server: true,
                effort,
                dangerously_skip_permissions: true,
                // The default would end every session after 15 minutes.
                print_timeout: None,
                ..Default::default()
            })),
        })
    }

    fn models(&self, a: &Account) -> Result<Vec<Model>> {
        models(&self.root, a)
    }

    fn is_signed_in(&self, a: &Account) -> Result<bool> {
        is_signed_in(&installed(a.vendor)?, a, &self.root)
    }

    fn change(&self, id: &str, how: &mut dyn FnMut(&mut Account)) -> Result<Account> {
        locked(&self.root, || {
            let mut account = read_account(&self.root, id)?;
            how(&mut account);
            // Of one that is gone nothing is noted any more, and nobody has to know.
            if account.removal != Some(Removal::Done) {
                write_account(&self.root, &account)?;
            }
            Ok(account)
        })
    }
}
