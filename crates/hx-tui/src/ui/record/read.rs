//! Reads one record and what stands around it, once, when its page is opened.
//!
//! The rules of [`crate::data`] hold here too. What is under embargo comes back as a sealed page
//! that carries nothing but its id, a sealed neighbour is only counted, and `break` questions,
//! grading sessions, exploits and audits have no page at all.

use std::collections::HashMap;

use chrono::{DateTime, Local};
use hx_bench::morning::open_verified_ledger;
use hx_core::{load_charter, EmbargoedLegs, Ledger};
use hx_release::actuator::load_action;
use hx_release::controller::load_release;
use rusqlite::types::Value as Cell;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

use super::{Link, Number, Record};
use crate::app::App;
use crate::data::{self, advice, LegVerdict};
use crate::kit;
use crate::landscape::{epoch, Known};
use crate::text::{ago, capital, count, origin, plain, signed, span};
use crate::ui::decide::proposal_title;

type Read<T> = Result<T, Box<dyn std::error::Error>>;

/// Neighbours read for one page. A base has hundreds.
pub(super) const MOST: usize = 60;

/// A record, and the ids it names itself.
type Found = Option<(Record, Vec<String>)>;

struct Reader<'a> {
    app: &'a App,
    ledger: &'a Ledger,
    embargo: EmbargoedLegs,
}

pub fn page(app: &App, id: &str) -> Read<Option<Record>> {
    let verified = open_verified_ledger(&app.home)?;
    let ledger = &verified.ledger;
    let embargo = EmbargoedLegs::load(ledger.connection())?;
    let reader = Reader {
        app,
        ledger,
        embargo,
    };
    let Some((mut page, cites)) = reader.record(id)? else {
        return Ok(None);
    };
    if page.sealed {
        return Ok(Some(page));
    }
    let mut cited = reader.cited_by(id)?;
    if let Some(leg) = page.leg.take() {
        cited.extend(reader.handed_in(&leg, &mut page)?);
    }
    if let Some(won) = page.won_in.take() {
        cited.insert(0, won);
    }
    let mut seen = vec![id.to_string()];
    let own = cites.into_iter().map(|i| (true, i));
    for (own, other) in own.chain(cited.into_iter().map(|i| (false, i))) {
        if seen.contains(&other) || page.links.len() >= MOST {
            continue;
        }
        if let Some((near, _)) = reader.record(&other)? {
            if near.sealed {
                page.hidden += 1;
            } else {
                page.links.push(Link {
                    id: near.id,
                    own,
                    // The title says it already.
                    words: if near.short == page.title {
                        "the question it answers".to_string()
                    } else {
                        near.short
                    },
                });
            }
        }
        seen.push(other);
    }
    Ok(Some(page))
}

/// One row of the view, by the names of its columns.
struct Row(HashMap<String, Cell>);

impl Row {
    fn cell(&self, name: &str) -> Option<&Cell> {
        debug_assert!(self.0.contains_key(name), "no column {name}");
        self.0.get(name)
    }

    /// A text that says something.
    fn opt(&self, name: &str) -> Option<String> {
        match self.cell(name)? {
            Cell::Text(t) if !t.trim().is_empty() => Some(t.clone()),
            _ => None,
        }
    }

    fn text(&self, name: &str) -> String {
        self.opt(name).unwrap_or_default()
    }

    fn num(&self, name: &str) -> Option<f64> {
        match self.cell(name)? {
            Cell::Real(v) => Some(*v),
            Cell::Integer(v) => Some(*v as f64),
            _ => None,
        }
    }

    /// A value and its error, from two columns.
    fn number(&self, mean: &str, se: &str) -> Option<Number> {
        let se = self.num(se).unwrap_or(0.0);
        self.num(mean).map(|mean| Number::new(mean, se))
    }

    fn is(&self, name: &str) -> bool {
        self.num(name).is_some_and(|v| v != 0.0)
    }

    fn ids(&self, name: &str) -> Vec<String> {
        ids(&self.text(name))
    }
}

fn ids(json: &str) -> Vec<String> {
    let list: Vec<Value> = serde_json::from_str(json).unwrap_or_default();
    let texts = list.iter().filter_map(Value::as_str);
    texts.map(str::to_string).collect()
}

fn who_wrote(by: &str) -> &str {
    match by {
        "owner" => "you",
        "bench" => "the measuring service",
        "runner" => "the harness",
        "strategist" => "the strategist",
        "watcher" => "the watcher of the public list",
        other => other,
    }
}

/// Where something stands that leaves this machine with the owner's word.
fn outside(state: &str, never_sent: bool) -> &'static str {
    match state {
        "staged" => "waits for you",
        "approved" => "approved by you, not sent yet",
        "sent" => "sent, no answer yet",
        "accepted" => "sent and accepted",
        "handed" => "handed to you to carry out",
        "done" => "done",
        "refused" if never_sent => "declined, never sent",
        "refused" => "sent and refused",
        _ => "sent, and nobody knows what became of it",
    }
}

/// Why the judge ruled so, from the numbers stored with the verdict.
fn why(outcome: &str, mean: f64, se: f64, jobs: usize) -> String {
    let times = mean.abs() / se.max(1e-9);
    let exact = se <= 1e-9;
    let jobs = count(jobs, "job");
    match outcome {
        "accepted" | "worse" if exact => "It came out the same every time.".to_string(),
        "accepted" | "worse" => {
            format!("{times:.1} times its own error: not chance.")
        }
        "level" => format!(
            "After {jobs}, no gain worth keeping is possible any more. This form is closed, the \
             pool is not."
        ),
        "stopped" => {
            format!("Nothing showed at an early look, after {jobs}. That closes nothing.")
        }
        "unresolved" => format!(
            "After {jobs}, a gain worth keeping is neither shown nor ruled out. That closes \
             nothing."
        ),
        _ => "What it does cannot be measured here. It is carried without credit.".to_string(),
    }
}

impl From<&LegVerdict> for Number {
    fn from(v: &LegVerdict) -> Self {
        Self {
            mean: v.mean,
            se: v.se,
            gain: v.outcome == "accepted",
            origin: v.origin.clone(),
            unit: v.unit.clone(),
        }
    }
}

impl Record {
    fn fact(&mut self, name: &'static str, words: impl Into<String>) {
        self.facts.push((name, words.into()));
    }

    fn detail(&mut self, name: &'static str, words: impl Into<String>) {
        self.more.push((name, words.into()));
    }

    /// How long ago in sight, and the day and the hour among the details.
    fn since(&mut self, app: &App, name: &'static str, ts: &str) {
        let Some(at) = epoch(ts) else {
            return self.detail(name, ts);
        };
        self.fact(name, ago(app.now() - at));
        if let Ok(at) = DateTime::parse_from_rfc3339(ts) {
            let at = at.with_timezone(&Local).format("%-d %b %Y, %H:%M");
            self.detail("Date", at.to_string());
        }
    }

    fn free_lane(&mut self, unsteered: bool) {
        if unsteered {
            self.detail("Lane", "free lane, the strategist cannot touch it");
        }
    }

    /// Where a claim comes from matters most when nobody measured it here.
    fn known(&mut self, from: &str) {
        if from == "measured" {
            self.detail("Known", origin(from));
        } else {
            self.fact("Known", origin(from));
        }
    }
}

impl Reader<'_> {
    fn conn(&self) -> &Connection {
        self.ledger.connection()
    }

    fn row(&self, sql: &str, id: &str) -> Read<Option<Row>> {
        let read = |r: &rusqlite::Row| {
            let names = r.as_ref().column_names();
            let cells = names.iter().enumerate();
            let cells = cells.map(|(i, n)| Ok((n.to_string(), r.get(i)?)));
            cells.collect::<rusqlite::Result<_>>().map(Row)
        };
        Ok(self.conn().query_row(sql, [id], read).optional()?)
    }

    fn covers(&self, leg: Option<&str>, question: Option<&str>) -> bool {
        leg.is_some_and(|l| self.embargo.covers(l, question))
    }

    /// Did the leg behind this verdict report something nobody expected?
    fn is_surprise(&self, verdict: &str) -> bool {
        let snap = &self.app.snap;
        let mut legs = snap.legs.iter();
        legs.find(|l| l.verdicts.iter().any(|v| v.id == verdict))
            .is_some_and(|l| snap.surprised(&l.id))
    }

    /// What the range knows about a pool now.
    fn pool(&self, pool: Option<&str>) -> Known {
        let land = &self.app.snap.landscape;
        let i = land.pools.iter().position(|p| Some(&*p.key) == pool);
        i.map_or_else(Known::default, |i| {
            land.known(land.records.len()).swap_remove(i)
        })
    }

    fn record(&self, id: &str) -> Read<Found> {
        for read in [
            Self::question,
            Self::verdict,
            Self::claim,
            Self::leg,
            Self::proposal,
            Self::base,
            Self::piece,
            Self::release,
            Self::action,
            Self::goal,
            Self::calibration,
            Self::observation,
            Self::judge,
            Self::message,
        ] {
            if let Some(found) = read(self, id)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// Ids of the records that name this one.
    fn cited_by(&self, id: &str) -> Read<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT v.id, 1 AS o FROM verdict v JOIN series s ON v.series = s.id \
             WHERE s.leg = ?1 OR s.question = ?1 \
             UNION SELECT id, 2 FROM leg WHERE question = ?1 OR succeeds = ?1 \
             UNION SELECT id, 3 FROM claim WHERE leg = ?1 OR verdict = ?1 OR judge = ?1 \
                OR instr(evidence, ?2) OR instr(depends_on, ?2) OR instr(statement, ?3) \
             UNION SELECT id, 4 FROM piece WHERE question = ?1 OR verdict = ?1 \
             UNION SELECT id, 5 FROM base WHERE parent = ?1 OR verdict = ?1 OR instr(pieces, ?2) \
             UNION SELECT id, 6 FROM proposal \
                WHERE question = ?1 OR run = ?1 OR instr(payload, ?2) \
             UNION SELECT id, 7 FROM question \
                WHERE price = ?1 OR judge = ?1 OR instr(sources, ?2) \
                OR (goal = ?1 AND state <> 'closed') \
             UNION SELECT id, 8 FROM observation WHERE action = ?1 \
             UNION SELECT id, 9 FROM judge WHERE goal = ?1 OR supersedes = ?1 \
             ORDER BY 2, 1",
        )?;
        let rows = stmt.query_map([id, &format!("\"{id}\""), &format!("[{id}]")], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn question(&self, id: &str) -> Read<Found> {
        let Some(q) = self.row("SELECT * FROM question WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let kind = q.text("kind");
        if kind == "break" {
            return Ok(None);
        }
        let snap = &self.app.snap;
        let legs = || {
            let own = |l: &&data::Leg| l.question.as_deref() == Some(id);
            snap.legs.iter().filter(own)
        };
        let sealed = legs().filter(|l| l.sealed && !l.is_live()).count();
        let results = || legs().flat_map(|l| &l.verdicts);
        let best = results().max_by(|a, b| {
            let gain = |v: &LegVerdict| v.outcome == "accepted";
            gain(a).cmp(&gain(b)).then(a.mean.total_cmp(&b.mean))
        });

        let mut page = Record::new(id, "question", q.text("statement"));
        if let Some(v) = best {
            let word = kit::outcome(&v.outcome);
            page.why = match results().count() {
                1 => format!("The one result so far: {word}."),
                n => format!("The best of {n} results so far: {word}."),
            };
            page.number = Some(v.into());
            page.surprise = self.is_surprise(&v.id);
        } else if let Some((mean, se, _)) = self.pool(q.opt("pool").as_deref()).price {
            let most = match self.pool(q.opt("pool").as_deref()).price_measured {
                true => "The most its pool can give.",
                false => "A guess at the most its pool can give.",
            };
            page.why = format!("{most} The question has no result yet.");
            page.number = Some(Number::new(mean, se));
        } else {
            page.why = "It has no result yet.".to_string();
        }
        let state = q.text("state");
        let now = match state.as_str() {
            "open" => "waits for a free leg",
            "active" => "a leg is on it",
            "waiting" => "its leg waits for a measurement",
            "blocked" => "held back after failing twice",
            other => other,
        };
        let first = if q.is("pinned") { ", goes first" } else { "" };
        page.fact("Now", format!("{now}{first}"));
        if sealed > 0 {
            let legs = count(sealed, "finished leg");
            page.fact("Sealed", format!("{legs}, {}", kit::SEALED));
        } else {
            // What a sealed leg answered is as sealed as the leg.
            page.facts.extend(q.opt("answer").map(|a| ("Answer", a)));
            page.facts.extend(q.opt("reason").map(|r| ("Reason", r)));
        }
        if let Some(t) = q.num("target") {
            page.fact("Target", signed(t));
        }
        let asks = match kind.as_str() {
            "account" => "account for where the cost goes",
            "build" => "build it and prove the gain",
            "lift" => "lift a published piece",
            "combine" => "combine two pieces",
            "measure-design" => "design how progress is measured",
            "judge-build" => "build the judge",
            _ => "do something this screen has no word for",
        };
        page.detail("Asks to", asks);
        page.more.extend(q.opt("pool").map(|p| ("Pool", plain(&p))));
        page.free_lane(q.is("unsteered"));
        page.detail("Asked by", who_wrote(&q.text("origin")));
        page.since(self.app, "Asked", &q.text("created_at"));
        page.pinned = (state != "closed").then_some(q.is("pinned"));
        page.reopen = matches!(state.as_str(), "closed" | "blocked");
        let mut cites: Vec<String> = q.opt("price").into_iter().collect();
        cites.extend(q.ids("sources"));
        cites.extend(q.opt("base").into_iter().chain(q.opt("goal")));
        Ok(Some((page, cites)))
    }

    fn verdict(&self, id: &str) -> Read<Found> {
        let sql =
            "SELECT v.*, s.base, s.use, s.leg, s.artifact, q.kind, q.pool, q.statement AS asked, \
                          l.family, q.unsteered, \
                          COALESCE(s.question, l.question) AS question \
                   FROM verdict v JOIN series s ON v.series = s.id \
                   LEFT JOIN leg l ON s.leg = l.id \
                   LEFT JOIN question q ON COALESCE(s.question, l.question) = q.id \
                   WHERE v.id = ?1 AND v.outcome <> 'continue'";
        let Some(v) = self.row(sql, id)? else {
            return Ok(None);
        };
        if matches!(v.text("use").as_str(), "exploit" | "audit") || v.text("kind") == "break" {
            return Ok(None);
        }
        let (leg, question) = (v.opt("leg"), v.opt("question"));
        if self.covers(leg.as_deref(), question.as_deref()) {
            return Ok(Some((Record::sealed(id, "result"), Vec::new())));
        }
        let pool = v.opt("pool");
        let on = pool.as_deref().map_or("this build".to_string(), plain);
        let outcome = v.text("outcome");
        let short = match outcome.as_str() {
            "rider" => format!("carried, not measured: {on}"),
            other => format!("{} on {on}", kit::outcome(other)),
        };
        // The name it has in every list, and what the judge found under it.
        let title = v.opt("asked").unwrap_or_else(|| capital(&short));
        let mut page = Record::new(id, "result", title);
        page.leg = leg.clone();
        let (mean, se) = (v.num("mean").unwrap_or(0.0), v.num("se").unwrap_or(0.0));
        let jobs = v.num("jobs_used").unwrap_or(0.0) as usize;
        page.why = format!("{}. {}", capital(&short), why(&outcome, mean, se, jobs));
        page.short = short;
        page.number = Some(Number {
            gain: outcome == "accepted",
            origin: v.text("origin"),
            unit: self.app.snap.unit.of(&v.text("judge_lock")),
            ..Number::new(mean, se)
        });
        page.surprise = leg.as_deref().is_some_and(|l| self.app.snap.surprised(l));
        if let Some(t) = v.opt("tripwire") {
            page.fact("Limit", format!("a limit of the goal was crossed: {t}"));
        }
        if let Some((most, _, _)) = self.pool(pool.as_deref()).price {
            page.fact("At most", format!("{} in this pool", signed(most)));
        }
        page.known(&v.text("origin"));
        page.since(self.app, "Ruled", &v.text("at"));
        let place = match v.text("rung").as_str() {
            "outcome" => ", on the result itself",
            "leading" => ", on an early sign of the result",
            "local" => ", measured here",
            _ => "",
        };
        let base = v.text("base");
        let jobs = count(jobs, "job");
        page.detail("Measured", format!("{jobs} against {base}{place}"));
        let plan: Value = serde_json::from_str(&v.text("plan")).unwrap_or_default();
        let planned = |k: &str| plan.get(k).and_then(Value::as_f64);
        if let Some(least) = planned("smallest_gain") {
            page.detail("Worth it", format!("from {}", signed(least)));
        }
        if let Some(times) = planned("accept_se") {
            page.detail("A gain is", format!("at least {times} times its own error"));
        }
        page.detail("Build", v.text("artifact"));
        if let Some(family) = v.opt("family") {
            page.detail("Built by", format!("a {family} session"));
        }
        page.free_lane(v.is("unsteered"));
        let cites = leg.into_iter().chain(question).chain([base]).collect();
        Ok(Some((page, cites)))
    }

    fn claim(&self, id: &str) -> Read<Found> {
        let sql = "SELECT c.*, q.kind AS asked, l.question, l.purpose \
                   FROM claim c LEFT JOIN leg l ON c.leg = l.id \
                   LEFT JOIN question q ON l.question = q.id WHERE c.id = ?1";
        let Some(c) = self.row(sql, id)? else {
            return Ok(None);
        };
        if c.text("asked") == "break" || c.text("purpose") == "grade" {
            return Ok(None);
        }
        let (kind, leg) = (c.text("kind"), c.opt("leg"));
        let covered = self.covers(leg.as_deref(), c.opt("question").as_deref());
        if c.opt("embargo").is_some() || covered {
            return Ok(Some((Record::sealed(id, "claim"), Vec::new())));
        }
        let mut page = match kind.as_str() {
            "price" => self.price(id, &c),
            "closure" => self.closure(id, &c)?,
            _ => note(id, &kind, &c),
        };
        if c.is("withdrawn") {
            let taken = ("Withdrawn", "do not rely on it".to_string());
            page.facts.insert(0, taken);
        } else if c.is("stale") {
            page.fact("Old", "measured on an older version, to be measured again");
        }
        page.known(&c.text("origin"));
        page.since(self.app, "Written", &c.text("added_at"));
        page.detail("Written by", who_wrote(&c.text("written_by")));
        let mut cites: Vec<String> = c.opt("verdict").into_iter().collect();
        cites.extend(c.ids("evidence"));
        cites.extend(c.ids("depends_on"));
        cites.extend(data::extract_cited_ids(&c.text("statement")));
        cites.extend(leg.into_iter().chain(c.opt("base")).chain(c.opt("judge")));
        Ok(Some((page, cites)))
    }

    /// The most a pool can give.
    fn price(&self, id: &str, c: &Row) -> Record {
        let removed = plain(&c.text("removed"));
        let on = c.opt("pool").map_or(removed.clone(), |p| plain(&p));
        let short = format!("the most {on} can give");
        let mut page = Record::new(id, "pool size", capital(&short));
        page.short = short;
        page.why = format!(
            "{} was taken out. This is what it saved.",
            capital(&removed)
        );
        page.number = c.number("value", "se");
        let won = self.pool(c.opt("pool").as_deref()).won;
        let so_far = won.as_ref().map(|w| signed(w.0));
        page.fact("Won so far", so_far.unwrap_or("nothing".to_string()));
        page.won_in = won.map(|w| w.2);
        page.detail("In full", c.text("statement"));
        page
    }

    fn closure(&self, id: &str, c: &Row) -> Read<Record> {
        let form = c.opt("form").unwrap_or_else(|| c.text("statement"));
        let short = format!("closed: {form}");
        let mut page = Record::new(id, "dead end", capital(&short));
        page.short = short;
        page.why = capital(&c.text("killed_by"));
        match c.text("scope").as_str() {
            "form" => page.fact("Holds for", "this exact form; the pool stays open"),
            other => page.fact("Holds for", plain(other)),
        }
        match c.opt("reopened_by") {
            Some(q) => page.fact("Reopened", format!("as {q}")),
            None => page.reopen = true,
        }
        if let Some(v) = c.opt("verdict") {
            let near = self.verdict(&v)?.filter(|(p, _)| !p.sealed);
            page.number = near.and_then(|(p, _)| p.number);
        }
        page.detail("In full", c.text("statement"));
        Ok(page)
    }

    fn leg(&self, id: &str) -> Read<Found> {
        // The snapshot has no `break` and no grading session.
        let Some(leg) = self.app.snap.leg(id) else {
            return Ok(None);
        };
        if leg.sealed && !leg.is_live() {
            return Ok(Some((Record::sealed(id, "leg"), Vec::new())));
        }
        let statement = || leg.statement.clone();
        let on = leg.pool.as_deref().map_or_else(statement, plain);
        let mut page = Record::new(id, "leg", format!("A {} session on {on}", leg.family));
        page.short = format!("{} session on {on}", leg.family);
        let result = leg.verdicts.first();
        page.why = match (leg.state.as_str(), result) {
            ("starting" | "running", _) => "It is at work.".to_string(),
            ("waiting", _) => "It is parked until its measurement comes back.".to_string(),
            ("lost", _) => {
                let how = leg.end_class.as_ref();
                let how = how.map_or(String::new(), |c| format!(" ({})", c.to_lowercase()));
                format!("It was lost{how}. Its work so far is saved.")
            }
            (_, Some(v)) => format!("Measured: {}.", kit::outcome(&v.outcome)),
            _ => "It finished without a measured result.".to_string(),
        };
        page.number = result.map(Number::from);
        page.surprise = self.app.snap.surprised(id);
        page.since(self.app, "Started", &leg.started_at);
        page.more
            .extend(leg.agent_seconds.map(|s| ("Worked", span(s))));
        page.detail("Model", &leg.model);
        page.detail("Plan", &leg.provider);
        page.free_lane(leg.unsteered);
        let cites = leg.question.iter().cloned().chain([leg.base.clone()]);
        Ok(Some((page, cites.collect())))
    }

    /// What the leg behind a result wrote itself, and the records it names as evidence.
    fn handed_in(&self, leg: &str, page: &mut Record) -> Read<Vec<String>> {
        let Some(result) = data::load_leg_detail(&self.app.home, leg)?.result else {
            return Ok(Vec::new());
        };
        let mut own = vec![("It says", result.summary)];
        own.extend(result.surprises.into_iter().map(|s| ("Surprise", s)));
        own.retain(|(_, t)| !t.trim().is_empty());
        page.facts.splice(0..0, own);
        if !result.unfinished.trim().is_empty() {
            page.detail("Left open", result.unfinished);
        }
        Ok(result.evidence)
    }

    fn proposal(&self, id: &str) -> Read<Found> {
        let Some(p) = self.app.snap.proposals.iter().find(|p| p.id == id) else {
            return Ok(None);
        };
        let title = proposal_title(&self.app.snap, p);
        let mut page = Record::new(id, "proposal", &title);
        page.short = format!("proposal: {title}");
        page.waits = p.state == "staged";
        page.why = match p.state.as_str() {
            "staged" => "The strategist proposes it. It waits for you.",
            "accepted" => "You accepted it, and the swarm took it up.",
            "rejected" => "You declined it.",
            "expired" => "It ran out before it was decided.",
            "refused" => "The rules refused it. It never reached you.",
            other => other,
        }
        .to_string();
        let field = |k: &str| p.payload.get(k).filter(|v| !v.is_null());
        let text = |k: &str| field(k).and_then(Value::as_str).map(str::to_string);
        let reason = p.reason.clone().filter(|r| !r.trim().is_empty());
        page.facts.extend(reason.map(|r| ("Reason", r)));
        page.facts.extend(text("pool").map(|p| ("Pool", plain(&p))));
        if let Some(n) = field("card_allowance").and_then(Value::as_u64) {
            page.fact("May use", count(n as usize, "measurement"));
        }
        let (name, at) = match page.waits {
            true => ("Made", &p.created_at),
            false => ("Decided", &p.changed_at),
        };
        page.since(self.app, name, at);
        let sources = field("sources").map(Value::to_string);
        let mut cites = ids(&sources.unwrap_or_default());
        cites.extend(
            ["price", "target_id", "target"]
                .into_iter()
                .filter_map(text),
        );
        cites.extend(p.question.clone().into_iter().chain(p.run.clone()));
        Ok(Some((page, cites)))
    }

    fn base(&self, id: &str) -> Read<Found> {
        let Some(b) = self.row("SELECT * FROM base WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let bases = &self.app.snap.bases;
        let newest = bases.last().is_some_and(|b| b.id == id);
        let (title, short) = if newest {
            (
                "The current version: every build is compared with it",
                "the current version",
            )
        } else {
            ("An earlier version", "an earlier version")
        };
        let mut page = Record::new(id, "version", title);
        page.short = short.to_string();
        let pieces = b.ids("pieces");
        let own = bases.iter().find(|b| b.id == id);
        let result = own.and_then(|b| b.verdict.as_ref());
        page.number = result.map(Number::from);
        page.why = match result {
            _ if own.is_some_and(|b| b.sealed) => format!("Its measure is {}.", kit::SEALED),
            Some(v) => format!(
                "All its pieces together, against the version before it: {}.",
                kit::outcome(&v.outcome)
            ),
            None => "It was never measured as a whole, and the gains of its pieces do not add up \
                     to a fact."
                .to_string(),
        };
        let confirmed = b.is("owner_confirmed");
        page.fact(
            "Your word",
            if confirmed {
                "confirmed"
            } else {
                "not confirmed yet"
            },
        );
        page.facts.extend(b.opt("audit").map(|a| match a.as_str() {
            "pass" => ("Audit", "passed".to_string()),
            "fail" => ("Audit", "failed".to_string()),
            _ => ("Audit", a),
        }));
        page.since(self.app, "Since", &b.text("since"));
        let ours = b.text("origin") == "ours";
        let from = if ours { "ours" } else { "public" };
        let line = format!(
            "{} on the {} line",
            count(pieces.len(), "piece"),
            b.text("lineage")
        );
        page.detail("Made of", format!("{line}, {from}"));
        page.detail("Commit", b.text("commit_hash"));
        let parent = own.and_then(|b| b.parent.clone());
        let cites = b.opt("verdict").into_iter().chain(pieces).chain(parent);
        Ok(Some((page, cites.collect())))
    }

    /// Whether the judge's word on this verdict may not be read yet.
    fn is_sealed(&self, verdict: &str) -> Read<bool> {
        Ok(self.verdict(verdict)?.is_some_and(|(page, _)| page.sealed))
    }

    fn piece(&self, id: &str) -> Read<Found> {
        let Some(p) = self.row("SELECT * FROM piece WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let switch = p.text("switch");
        let name = plain(switch.strip_prefix("sw_").unwrap_or(&switch));
        let mut page = Record::new(id, "piece", format!("One piece of the version: {name}"));
        page.short = name;
        let state = p.text("state");
        page.why = match state.as_str() {
            "confirmed" => "It is kept and confirmed.",
            "provisional" => "It is kept, not yet confirmed together with the others.",
            "released" => "It is released.",
            "rider" => "It is carried. What it does cannot be measured here.",
            _ => "It is dropped.",
        }
        .to_string();
        page.number = p.number("value", "se").map(|n| Number {
            gain: matches!(state.as_str(), "confirmed" | "provisional" | "released"),
            ..n
        });
        if let Some(v) = p.opt("verdict") {
            if self.is_sealed(&v)? {
                page.number = None;
                page.why = format!("Its measure is {}.", kit::SEALED);
            }
        }
        page.since(self.app, "Changed", &p.text("changed_at"));
        page.detail("Switch", switch);
        page.detail("Patch", p.text("patch_hash"));
        let cites = [p.opt("verdict"), p.opt("question"), p.opt("base")];
        Ok(Some((page, cites.into_iter().flatten().collect())))
    }

    fn release(&self, id: &str) -> Read<Found> {
        let Some(r) = load_release(self.ledger, id)? else {
            return Ok(None);
        };
        let mut page = Record::new(id, "release", "A release of one exact version");
        page.short = "release of one exact version".to_string();
        page.waits = r.state.as_str() == "staged";
        page.why = match r.chance {
            Some(chance) => format!("{}.", advice(chance).1),
            None => "Its chance to pass is not known.".to_string(),
        };
        page.chance = r.chance;
        let never_sent = r.official_id.is_none() && r.result.is_none();
        page.fact("Now", outside(r.state.as_str(), never_sent));
        page.fact("Hash", &r.tree);
        let report = r.export_report_hash.filter(|h| !h.trim().is_empty());
        let export = match report {
            Some(_) => "checked, the report is stored",
            None => "not checked, so it cannot be approved",
        };
        page.fact("Export", export);
        page.facts.extend(r.official_id.map(|o| ("Outside id", o)));
        page.since(self.app, "Changed", &r.changed_at);
        Ok(Some((page, Vec::new())))
    }

    fn action(&self, id: &str) -> Read<Found> {
        let Some(a) = load_action(self.ledger, id)? else {
            return Ok(None);
        };
        let name = plain(&a.action_type);
        let mut page = Record::new(id, "action", capital(&name));
        page.short = format!("action: {name}");
        page.waits = a.state.as_str() == "staged";
        page.why = "It happens outside this machine, and only with your word.".to_string();
        page.fact("Now", outside(a.state.as_str(), true));
        page.fact("Hash", &a.payload);
        let by = match a.mode {
            hx_core::ActionMode::Manual => "you, by hand",
            _ => "the release program, through an official interface",
        };
        page.fact("Sent by", by);
        page.since(self.app, "Changed", &a.changed_at);
        Ok(Some((page, vec![a.goal])))
    }

    fn goal(&self, id: &str) -> Read<Found> {
        let Some(g) = self.row("SELECT created_at FROM goal WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let (state, charter, _, _) = load_charter(self.ledger, id)?;
        let mut page = Record::new(id, "goal", charter.goal.statement);
        page.why = format!("Done when: {}", charter.done.text);
        page.fact("Now", state.as_str());
        if let Some(h) = charter.goal.horizon {
            // A date keeps its day. Anything else was written by a person and stays whole.
            let day = h.get(..10).filter(|_| epoch(&h).is_some());
            page.fact("Until", day.unwrap_or(&h));
        }
        page.since(self.app, "Stated", &g.text("created_at"));
        let newest = self.app.snap.bases.last().map(|b| b.id.clone());
        Ok(Some((page, newest.into_iter().collect())))
    }

    fn calibration(&self, id: &str) -> Read<Found> {
        let Some(c) = self.row("SELECT * FROM calibration WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let title = "How far our reading is from the official one";
        let mut page = Record::new(id, "calibration", title);
        page.short = "our reading against the official one".to_string();
        page.number = c.number("offset_value", "error");
        page.why = format!("For trees of the {} line.", c.text("lineage"));
        let trust = c.opt("state").map(|s| match s.as_str() {
            "proven" => "proven",
            "stale" => "out of date",
            _ => "not proven yet",
        });
        page.facts.extend(trust.map(|t| ("Trust", t.to_string())));
        if let Some(n) = c.num("points") {
            page.fact("Rests on", count(n as usize, "known point"));
        }
        page.since(self.app, "Measured", &c.text("at"));
        if let (Some(a), Some(b)) = (c.opt("from_metric"), c.opt("to_metric")) {
            page.detail("Relates", format!("{} to {}", plain(&a), plain(&b)));
        }
        Ok(Some((page, c.ids("trees"))))
    }

    fn observation(&self, id: &str) -> Read<Found> {
        let Some(o) = self.row("SELECT * FROM observation WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let value = o.num("value").unwrap_or(0.0);
        let title = format!("{}: {value}", plain(&o.text("metric")));
        let mut page = Record::new(id, "observation", &title);
        page.short = format!("observed {title}");
        let source = match o.text("source").as_str() {
            "import" => "your own export",
            _ => "an official interface",
        };
        page.why = format!("Read from the outside world, through {source}.");
        if o.is("unexplained") {
            page.fact("Note", "nothing we did explains it");
        }
        page.since(self.app, "Read", &o.text("read_at"));
        Ok(Some((page, o.opt("action").into_iter().collect())))
    }

    fn judge(&self, id: &str) -> Read<Found> {
        let Some(j) = self.row("SELECT * FROM judge WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let goal = j.text("goal");
        let version = j.num("version").unwrap_or(0.0);
        let short = format!("the judge of {goal}, version {version}");
        let mut page = Record::new(id, "judge", capital(&short));
        page.short = short;
        page.why = match j.text("kind").as_str() {
            "program" => "A program measures it.",
            "pairwise" => "Two builds are graded side by side, blind.",
            _ => "Actions in the world, compared in blocks of time.",
        }
        .to_string();
        let state = j.text("state");
        let now = match state.as_str() {
            "locked" => "locked: nothing can change it",
            "tested" => "tested, waits for your lock",
            "superseded" => "replaced by a later one",
            other => other,
        };
        page.fact("Now", now);
        page.since(self.app, "Changed", &j.text("changed_at"));
        page.more.extend(j.opt("lock_hash").map(|h| ("Lock", h)));
        Ok(Some((page, vec![goal])))
    }

    /// A message of the strategist. Its words are in the conversation; here is where it came from.
    fn message(&self, id: &str) -> Read<Found> {
        let Some(m) = self.row("SELECT * FROM strategist_run WHERE id = ?1", id)? else {
            return Ok(None);
        };
        let mut page = Record::new(id, "message", "The strategist spoke up");
        page.short = "message of the strategist".to_string();
        page.why = match m.text("trigger").as_str() {
            "talk" => "You asked it something.",
            "digest" => "Its regular summary.",
            _ => "Something in the ledger woke it.",
        }
        .to_string();
        page.since(self.app, "Said", &m.text("started_at"));
        page.detail("Model", m.text("model"));
        Ok(Some((page, vec![m.text("goal")])))
    }
}

/// A card, a fact, a note, or an issue with the judge.
fn note(id: &str, kind: &str, c: &Row) -> Record {
    let word = match kind {
        "card" => "card",
        "fact" => "fact",
        "issue" => "judge issue",
        _ => "note",
    };
    let mut page = Record::new(id, word, c.text("statement"));
    page.short = format!("{word}: {}", page.title);
    page.why = match c.text("direction").as_str() {
        "over" => "It says that the judge reads too high here.".to_string(),
        "under" => "It says that the judge reads too low here.".to_string(),
        _ => String::new(),
    };
    for (name, column) in [
        ("Because", "mechanism"),
        ("Rests on", "count_behind"),
        ("To settle it", "cheapest_test"),
    ] {
        page.facts.extend(c.opt(column).map(|t| (name, t)));
    }
    page.more.extend(c.opt("pool").map(|p| ("Pool", plain(&p))));
    page
}
