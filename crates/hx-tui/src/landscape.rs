//! What the ledger knows about each pool of gain, as a list of dated records.
//!
//! The range and the replay are both read from here. Three rules hold for every record:
//! - nothing under embargo gets in: a withheld pool has a name and no number;
//! - audits, exploit series and `break` questions are never read;
//! - no number is computed that the ledger does not hold. Heights are measured values.

use std::collections::{BTreeMap, BTreeSet};

use chrono::DateTime;
use hx_core::{EmbargoedLegs, Ledger};

use crate::data::Unit;

/// One dated fact about a pool.
#[derive(Debug, Clone, PartialEq)]
pub enum Fact {
    /// A question was filed on the pool.
    Asked { statement: String },
    /// The size of the pool was measured, or read, or derived: `measured` says which.
    Priced {
        value: f64,
        se: f64,
        measured: bool,
        stale: bool,
    },
    /// The judge ruled on a build.
    Ruled {
        outcome: String,
        mean: f64,
        se: f64,
        leg: String,
        origin: String,
        unit: Option<String>,
    },
    /// An exact form was closed, with the reason that killed it.
    Closed { killed_by: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub id: String,
    /// Seconds since the epoch, as stamped by the harness.
    pub at: f64,
    pub pool: usize,
    pub fact: Fact,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pool {
    pub key: String,
    /// The latest question asked about it, or the statement of its price.
    pub statement: String,
    /// Finished legs whose results are still under embargo. Their numbers are never read.
    pub hidden_legs: usize,
    /// Under embargo with nothing else known: the pool has a name and no number.
    pub withheld: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Landscape {
    pub pools: Vec<Pool>,
    /// Oldest first.
    pub records: Vec<Record>,
    /// Median standard error of the verdicts: what this instrument cannot tell from zero.
    pub noise: Option<f64>,
}

/// What was known about one pool at some moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Known {
    pub asked: bool,
    /// `(value, standard error, id)` of the latest price.
    pub price: Option<(f64, f64, String)>,
    pub price_stale: bool,
    /// Read off a trial, and not a guess or a derivation.
    pub price_measured: bool,
    /// `(mean, standard error, id)` of the best accepted verdict.
    pub won: Option<(f64, f64, String)>,
    pub closed_by: Option<String>,
    /// How often the judge ruled there.
    pub verdicts: usize,
    /// Gains accepted after the price was measured: what they took is no longer in it.
    since_price: Vec<f64>,
}

impl Known {
    /// Height of the hill: the measured ceiling, or the gain where it went past the ceiling.
    pub fn height(&self) -> f64 {
        let price = self.price.as_ref().map_or(0.0, |p| p.0);
        price.max(self.gain()).max(0.0)
    }

    pub fn gain(&self) -> f64 {
        self.won.as_ref().map_or(0.0, |w| w.0.max(0.0))
    }

    pub fn se(&self) -> f64 {
        match (&self.price, &self.won) {
            (Some(p), Some(w)) if w.0 > p.0 => w.1,
            (Some(p), _) => p.1,
            (None, Some(w)) => w.1,
            (None, None) => 0.0,
        }
    }

    /// Gain still there to win. Unknown without a ceiling, and after two gains against the same
    /// one: they were measured apart, so what they took together is not known.
    pub fn left(&self) -> Option<f64> {
        let price = self.price.as_ref()?.0;
        match self.since_price[..] {
            [] => Some(price),
            [won] => Some((price - won).max(0.0)),
            _ => None,
        }
    }
}

impl Landscape {
    /// What was known after the first `upto` records.
    pub fn known(&self, upto: usize) -> Vec<Known> {
        let mut out = vec![Known::default(); self.pools.len()];
        for r in self.records.iter().take(upto) {
            let k = &mut out[r.pool];
            match &r.fact {
                Fact::Asked { .. } => k.asked = true,
                Fact::Priced {
                    value,
                    se,
                    measured,
                    stale,
                } => {
                    k.price = Some((*value, *se, r.id.clone()));
                    k.price_stale = *stale;
                    k.price_measured = *measured;
                    k.since_price.clear();
                }
                Fact::Ruled {
                    outcome, mean, se, ..
                } => {
                    k.verdicts += 1;
                    if outcome == "accepted" {
                        k.since_price.push(*mean);
                    }
                    if outcome == "accepted" && k.won.as_ref().is_none_or(|w| *mean > w.0) {
                        k.won = Some((*mean, *se, r.id.clone()));
                    }
                }
                Fact::Closed { killed_by } => k.closed_by = Some(killed_by.clone()),
            }
        }
        out
    }

    /// A hill is a ceiling: measured, read or guessed. Without one there is nothing to draw.
    pub fn has_hills(&self) -> bool {
        let mut facts = self.records.iter().map(|r| &r.fact);
        facts.any(|f| matches!(f, Fact::Priced { .. }))
    }

    /// Top of the scale: the tallest hill the ledger has ever held, so a replay never rescales.
    /// Never zero.
    pub fn scale(&self) -> f64 {
        self.records
            .iter()
            .filter_map(|r| match &r.fact {
                Fact::Priced { value, .. } => Some(*value),
                Fact::Ruled { outcome, mean, .. } if outcome == "accepted" => Some(*mean),
                _ => None,
            })
            .fold(1e-6, f64::max)
    }
}

pub(crate) fn epoch(ts: &str) -> Option<f64> {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.timestamp_millis() as f64 / 1000.0)
}

/// Reads the landscape from the ledger's view.
///
/// Only the hills of `goal`, and those that belong to none: two goals share no scale.
pub fn load(ledger: &Ledger, goal: Option<&str>, unit: &Unit) -> hx_core::Result<Landscape> {
    let conn = ledger.connection();
    let embargo = EmbargoedLegs::load(conn)?;
    let mut land = Landscape::default();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut pool_of_question: BTreeMap<String, usize> = BTreeMap::new();

    let mut pool = |land: &mut Landscape, key: &str, statement: &str| -> usize {
        let i = *index.entry(key.to_string()).or_insert_with(|| {
            land.pools.push(Pool {
                key: key.to_string(),
                statement: statement.to_string(),
                hidden_legs: 0,
                withheld: false,
            });
            land.pools.len() - 1
        });
        if !statement.is_empty() {
            land.pools[i].statement = statement.to_string();
        }
        i
    };

    // Prices first in creation order with questions, so a pool keeps its place on the ground.
    let mut stmt = conn.prepare(
        "SELECT 'q', id, statement, COALESCE(pool, id), 0.0, 0.0, '', 0, created_at, NULL, NULL \
         FROM question WHERE kind NOT IN ('break', 'judge-build') AND COALESCE(goal, ?1) IS ?1 \
         UNION ALL \
         SELECT 'c', c.id, c.statement, COALESCE(c.pool, c.removed, c.id), c.value, \
                COALESCE(c.se, 0.0), c.origin, c.stale, c.added_at, c.leg, q.id \
         FROM claim c LEFT JOIN leg l ON c.leg = l.id LEFT JOIN question q ON l.question = q.id \
         WHERE c.kind = 'price' AND c.withdrawn = 0 AND c.embargo IS NULL \
               AND COALESCE(q.kind, '') <> 'break' AND COALESCE(q.goal, ?1) IS ?1 \
         ORDER BY 9, 2",
    )?;
    let rows = stmt.query_map([goal], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, f64>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, i64>(7)? != 0,
            r.get::<_, String>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<String>>(10)?,
        ))
    })?;
    for row in rows {
        let (tag, id, statement, key, value, se, origin, stale, ts, leg, asked) = row?;
        if leg.is_some_and(|l| embargo.covers(&l, asked.as_deref())) {
            continue;
        }
        let is_question = tag == "q";
        let is_known = land.pools.iter().any(|p| p.key == key);
        let i = pool(
            &mut land,
            &key,
            if is_question || !is_known {
                &statement
            } else {
                ""
            },
        );
        let fact = if is_question {
            pool_of_question.insert(id.clone(), i);
            Fact::Asked { statement }
        } else {
            Fact::Priced {
                value,
                se,
                measured: origin == "measured",
                stale,
            }
        };
        land.records.push(Record {
            id,
            at: epoch(&ts).unwrap_or(0.0),
            pool: i,
            fact,
        });
    }

    let mut sealed: BTreeSet<String> = BTreeSet::new();
    let mut stmt = conn.prepare(
        "SELECT l.id, l.question, l.state FROM leg l LEFT JOIN question q ON l.question = q.id \
         WHERE l.purpose = 'work' AND COALESCE(q.kind, 'build') <> 'break'",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (leg, question, state) = row?;
        if !embargo.covers(&leg, question.as_deref()) {
            continue;
        }
        // A live leg has nothing to withhold yet; a finished one does.
        let live = matches!(state.as_str(), "running" | "starting" | "waiting");
        let pool = question.and_then(|q| pool_of_question.get(&q));
        if let Some(&i) = pool.filter(|_| !live) {
            land.pools[i].hidden_legs += 1;
        }
        sealed.insert(leg);
    }

    let mut stmt = conn.prepare(
        "SELECT v.id, v.outcome, v.mean, v.se, v.at, COALESCE(s.question, l.question), \
                COALESCE(s.leg, ''), v.origin, v.judge_lock \
         FROM verdict v JOIN series s ON v.series = s.id LEFT JOIN leg l ON s.leg = l.id \
         WHERE s.use = 'candidate' AND v.outcome <> 'continue' ORDER BY v.at, v.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, f64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
        ))
    })?;
    let mut errors = Vec::new();
    for row in rows {
        let (id, outcome, mean, se, at, question, leg, origin, lock) = row?;
        if sealed.contains(&leg) {
            continue;
        }
        let Some(&i) = question.as_ref().and_then(|q| pool_of_question.get(q)) else {
            continue;
        };
        errors.push(se);
        land.records.push(Record {
            id,
            at: epoch(&at).unwrap_or(0.0),
            pool: i,
            fact: Fact::Ruled {
                outcome,
                mean,
                se,
                leg,
                origin,
                unit: unit.of(&lock),
            },
        });
    }
    errors.sort_by(f64::total_cmp);
    land.noise = errors.get(errors.len() / 2).copied();

    let mut stmt = conn.prepare(
        "SELECT c.id, COALESCE(c.pool, ''), c.killed_by, c.added_at, c.leg, q.id \
         FROM claim c LEFT JOIN leg l ON c.leg = l.id LEFT JOIN question q ON l.question = q.id \
         WHERE c.kind = 'closure' AND c.withdrawn = 0 AND c.embargo IS NULL \
               AND c.reopened_by IS NULL AND COALESCE(q.kind, '') <> 'break' \
         ORDER BY c.added_at, c.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    for row in rows {
        let (id, key, killed_by, at, leg, question) = row?;
        if leg.is_some_and(|l| embargo.covers(&l, question.as_deref())) {
            continue;
        }
        if let Some(i) = land.pools.iter().position(|p| p.key == key) {
            land.records.push(Record {
                id,
                at: epoch(&at).unwrap_or(0.0),
                pool: i,
                fact: Fact::Closed { killed_by },
            });
        }
    }

    for (i, pool) in land.pools.iter_mut().enumerate() {
        pool.withheld = pool.hidden_legs > 0
            && !land
                .records
                .iter()
                .any(|r| r.pool == i && !matches!(r.fact, Fact::Asked { .. }));
    }
    land.records.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok(land)
}
