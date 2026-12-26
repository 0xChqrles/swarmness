//! Where a goal stands against its done rule, found in the ledger (`11-goals-and-judges.md` §3 & §8,
//! D42, D50). `hx goal close`, `hx goal show` and the morning page all ask here.

use rusqlite::{params, OptionalExtension};

use crate::brief::record_exists;
use crate::charter::{is_judge_frozen, load_charter, DoneEvidence, DoneRule};
use crate::error::Result;
use crate::judge_plan::MeasurementPlan;
use crate::ledger::Ledger;
use crate::strategist::goal_for_verdict;

/// A result, or one plain sentence that says why there is none.
type Found<T> = std::result::Result<T, String>;

/// What the ledger holds toward the done rule of one goal.
#[derive(Debug, Clone, PartialEq)]
pub struct DoneStanding {
    /// The best record that counts, with its value; `None` when nothing counts.
    pub evidence: Option<DoneEvidence>,
    /// `true` only when `evidence` meets the rule and may close the goal.
    pub met: bool,
    /// What is still missing, in the unit of the metric; 0 when met, `None` when nothing counts.
    pub missing: Option<f64>,
    /// One plain sentence for the owner: why it is met, or why not.
    pub why: String,
}

/// What the owner typed about the result: compared with the ledger, never evidence.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TypedEvidence {
    pub metric: Option<String>,
    pub value: Option<f64>,
    pub origin: Option<String>,
    pub rung: Option<String>,
    pub record: Option<String>,
}

/// Finds the record that meets the done rule of `goal`. Only reads. `None` when no done rule is
/// adopted.
pub fn done_standing(ledger: &Ledger, goal: &str) -> Result<Option<DoneStanding>> {
    let Some(rule) = load_charter(ledger, goal)?.3 else {
        return Ok(None);
    };
    let found = match rule.origin.as_str() {
        "measured" => best_version(ledger, goal, &rule)?,
        "observed" => latest_reading(ledger, goal, &rule)?,
        _ => Err("no program computes this share yet".to_string()),
    };
    Ok(Some(match found {
        Ok((record, value)) => DoneStanding {
            met: rule.satisfied_by_value(value),
            missing: Some(rule.missing(value)),
            why: format!(
                "{} is {value} ({record}), and the rule asks for {} {}",
                rule.metric, rule.op, rule.value
            ),
            evidence: Some(DoneEvidence {
                metric: rule.metric,
                value,
                origin: rule.origin,
                rung: rule.rung,
                record_id: Some(record),
            }),
        },
        Err(why) => DoneStanding {
            evidence: None,
            met: false,
            missing: None,
            why,
        },
    }))
}

/// The evidence on which `goal` may be closed as done, or why it may not. What the owner typed has
/// to agree with what the ledger holds.
pub fn done_evidence(
    ledger: &Ledger,
    goal: &str,
    typed: &TypedEvidence,
) -> Result<Found<DoneEvidence>> {
    let Some(standing) = done_standing(ledger, goal)? else {
        return Ok(Err(format!(
            "goal {goal} has no done rule yet; adopt a plan first"
        )));
    };
    let found = standing.evidence.as_ref();
    let record = found.and_then(|e| e.record_id.as_deref());
    if let Some(named) = typed.record.as_deref().filter(|r| Some(*r) != record) {
        if let Err(why) = weigh_named(ledger, goal, named)? {
            return Ok(Err(why));
        }
        if let (Some(id), Some(e)) = (record, found) {
            return Ok(Err(format!(
                "the ledger rests on {id} ({}), not on {named}",
                e.value
            )));
        }
    }
    let Some(e) = found else {
        return Ok(Err(standing.why));
    };
    for (what, said, is) in [
        ("metric", &typed.metric, &e.metric),
        ("origin", &typed.origin, &e.origin),
        ("rung", &typed.rung, &e.rung),
    ] {
        if let Some(said) = said.as_ref().filter(|s| *s != is) {
            return Ok(Err(format!("the result has {what} {is}, not {said}")));
        }
    }
    if let Some(said) = typed
        .value
        .filter(|v| !v.is_finite() || (v - e.value).abs() > 1e-9)
    {
        return Ok(Err(format!(
            "the ledger says {} ({}), not {said}",
            e.value,
            record.unwrap_or_default()
        )));
    }
    Ok(if standing.met {
        Ok(e.clone())
    } else {
        Err(standing.why)
    })
}

/// Whether the record that the owner names counts toward the done rule of `goal`.
fn weigh_named(ledger: &Ledger, goal: &str, record: &str) -> Result<Found<()>> {
    let Some(rule) = load_charter(ledger, goal)?.3 else {
        return Ok(Ok(()));
    };
    let is_in = |table: &str| -> Result<bool> {
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)");
        Ok(ledger
            .connection()
            .query_row(&sql, [record], |r| r.get(0))?)
    };
    let (is_verdict, is_reading) = (is_in("verdict")?, is_in("observation")?);
    if !is_verdict && !is_reading {
        return Ok(Err(if record_exists(ledger, record, None)? {
            format!("{record} is neither a result of the judge nor a reading")
        } else {
            format!("record {record} does not exist")
        }));
    }
    let weighed = match rule.origin.as_str() {
        "measured" if is_verdict => match judge_in_force(ledger, goal, &rule)? {
            Ok(judge) => weigh_versions(ledger, goal, &judge, Some(record))?.pop(),
            Err(why) => return Ok(Err(why)),
        },
        "observed" if is_reading => weigh_readings(ledger, goal, &rule, Some(record))?.pop(),
        // Nothing can be found for this origin yet: the standing says so.
        "owner" => return Ok(Ok(())),
        origin => return Ok(Err(format!("{record} is not a result of origin {origin}"))),
    };
    Ok(match weighed {
        Some((_, Err(why))) => Err(why),
        _ => Ok(()),
    })
}

// --- measured ----------------------------------------------------------------------------------

struct JudgeInForce {
    id: String,
    lock: String,
    /// The rung that the plan gives to the metric; the bench writes none on a verdict.
    rung: String,
}

/// The locked judge of `goal`, when it is not frozen, decides on the metric of `rule`, and `rule` is
/// the one of its own plan: an adopted plan changes nothing before its judge is locked.
fn judge_in_force(ledger: &Ledger, goal: &str, rule: &DoneRule) -> Result<Found<JudgeInForce>> {
    let row: Option<(String, Option<String>, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT j.id, j.lock_hash, p.plan_hash FROM judge j LEFT JOIN plan p ON p.id = j.plan \
             WHERE j.goal = ?1 AND j.state = 'locked' ORDER BY j.version DESC LIMIT 1",
            [goal],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, Some(lock), plan)) = row else {
        return Ok(Err(format!(
            "goal {goal} has no locked judge, so no result counts; lock its judge first"
        )));
    };
    if let Some(reason) = is_judge_frozen(ledger, &id)? {
        return Ok(Err(format!(
            "judge {id} is frozen ({reason}), so its results do not count"
        )));
    }
    let plan: Option<MeasurementPlan> = match plan {
        Some(hash) => toml::from_str(&String::from_utf8_lossy(&ledger.read_blob(&hash)?)).ok(),
        None => None,
    };
    let decision = plan.as_ref().and_then(|p| p.decision.as_ref());
    let own_rule = decision.and_then(|d| d.done_rule.as_ref());
    if own_rule.is_some_and(|own| own != rule) {
        return Ok(Err(newer_rule(ledger, goal, &id)?));
    }
    let metric = rule.metric.as_str();
    let rung = plan.as_ref().and_then(|p| {
        let mut stages = p.stage.iter();
        let decides = stages.any(|s| s.decides && s.metric.as_deref() == Some(metric));
        p.metric.iter().find(|m| decides && m.id == metric)
    });
    Ok(match rung {
        Some(m) => Ok(JudgeInForce {
            id,
            lock,
            rung: m.rung.as_str().to_string(),
        }),
        None => Err(format!("the locked judge {id} does not decide on {metric}")),
    })
}

/// Why no result counts while the done rule is not the one of the locked judge `locked`.
fn newer_rule(ledger: &Ledger, goal: &str, locked: &str) -> Result<String> {
    let next: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT id, plan FROM judge WHERE goal = ?1 AND plan IS NOT NULL \
               AND state IN ('proposed', 'building', 'tested') ORDER BY version DESC LIMIT 1",
            [goal],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match next {
        Some((judge, plan)) => {
            format!("the done rule comes from plan {plan}, whose judge {judge} is not locked yet")
        }
        None => format!("the done rule is not the one of the locked judge {locked}"),
    })
}

/// The best version that the judge in force accepted, with its own score: not its gain on the base.
fn best_version(ledger: &Ledger, goal: &str, rule: &DoneRule) -> Result<Found<(String, f64)>> {
    let judge = match judge_in_force(ledger, goal, rule)? {
        Ok(judge) => judge,
        Err(why) => return Ok(Err(why)),
    };
    let mut best: Option<(String, f64)> = None;
    let mut why = format!(
        "no accepted result of {} is recorded for goal {goal} yet",
        rule.metric
    );
    for (id, weighed) in weigh_versions(ledger, goal, &judge, None)? {
        match weighed {
            Ok(value) => {
                if best
                    .as_ref()
                    .is_none_or(|(_, b)| is_better(rule, value, *b))
                {
                    best = Some((id, value));
                }
            }
            Err(reason) => why = reason,
        }
    }
    Ok(best.ok_or(why))
}

fn is_better(rule: &DoneRule, value: f64, than: f64) -> bool {
    match rule.op.as_str() {
        ">=" | ">" => value > than,
        "<=" | "<" => value < than,
        _ => (value - rule.value).abs() < (than - rule.value).abs(),
    }
}

/// Every accepted verdict that belongs to `goal`, oldest first, or the one verdict that is asked for.
fn weigh_versions(
    ledger: &Ledger,
    goal: &str,
    judge: &JudgeInForce,
    only: Option<&str>,
) -> Result<Vec<(String, Found<f64>)>> {
    struct Row {
        id: String,
        series: String,
        artifact: String,
        outcome: String,
        se: f64,
        origin: String,
        lock: String,
        tripwire: Option<String>,
        rung: Option<String>,
        is_version: bool,
        sealing_leg: Option<String>,
    }
    let conn = ledger.connection();
    let mut stmt = conn.prepare(
        "SELECT v.id, v.series, s.artifact, v.outcome, v.se, v.origin, v.judge_lock, v.tripwire, \
                v.rung, s.use IN ('candidate','stack') AND COALESCE(q.kind, '') <> 'break', \
                CASE WHEN COALESCE(q.state, '') <> 'closed' AND EXISTS \
                  (SELECT 1 FROM series o WHERE o.leg = s.leg AND NOT EXISTS \
                    (SELECT 1 FROM verdict d WHERE d.series = o.id AND d.outcome <> 'continue')) \
                THEN s.leg END \
         FROM verdict v JOIN series s ON s.id = v.series LEFT JOIN leg l ON l.id = s.leg \
              LEFT JOIN question q ON q.id = COALESCE(s.question, l.question) \
         WHERE v.id = ?1 OR (?1 IS NULL AND v.outcome = 'accepted') ORDER BY v.rowid",
    )?;
    let rows: Vec<Row> = stmt
        .query_map([only], |r| {
            Ok(Row {
                id: r.get(0)?,
                series: r.get(1)?,
                artifact: r.get(2)?,
                outcome: r.get(3)?,
                se: r.get(4)?,
                origin: r.get(5)?,
                lock: r.get(6)?,
                tripwire: r.get(7)?,
                rung: r.get(8)?,
                is_version: r.get(9)?,
                sealing_leg: r.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut out = Vec::new();
    for v in rows {
        let id = &v.id;
        let owner = goal_for_verdict(conn, id)?;
        let is_ours = owner.as_deref() == Some(goal);
        if only.is_none() && !is_ours {
            continue;
        }
        let rung = v.rung.as_deref().unwrap_or(&judge.rung);
        let weighed = if !is_ours {
            Err(of_another_goal(id, owner.as_deref(), goal))
        } else if !v.is_version {
            Err(format!("{id} does not measure a version of the work"))
        } else if v.outcome != "accepted" {
            Err(format!("{id} was not accepted ({})", v.outcome))
        } else if v.lock != judge.lock {
            Err(format!(
                "{id} was not given by the locked judge {}",
                judge.id
            ))
        } else if v.origin != "measured" {
            Err(format!("{id} has origin {}, not measured", v.origin))
        } else if rung != "outcome" {
            Err(format!(
                "{id} is a {rung} result, and done needs an outcome"
            ))
        } else if let Some(wire) = &v.tripwire {
            Err(format!("{id} breaks the limit that {wire} watches"))
        } else if let Some(leg) = &v.sealing_leg {
            Err(format!(
                "{id} is sealed until the judge has ruled on the other measurement of leg {leg}"
            ))
        } else {
            let scores: Vec<f64> = conn
                .prepare(
                    "SELECT t.score FROM job j JOIN trial t ON t.job = j.id \
                     WHERE j.series = ?1 AND j.state = 'done' AND t.artifact = ?2 \
                       AND t.lead_in = 0 AND t.interrupted = 0 AND t.score IS NOT NULL",
                )?
                .query_map(params![v.series, v.artifact], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            match scores.first() {
                None => Err(format!("{id} has no score that counts")),
                // Without a spread the mean is the score itself.
                Some(&score) if v.se == 0.0 && scores.iter().all(|s| *s == score) => Ok(score),
                Some(_) => Err(
                    "a noisy score needs a confirmed base, and no command makes one yet"
                        .to_string(),
                ),
            }
        };
        out.push((v.id, weighed));
    }
    Ok(out)
}

fn of_another_goal(record: &str, owner: Option<&str>, goal: &str) -> String {
    match owner {
        Some(other) => format!("{record} belongs to goal {other}, not to goal {goal}"),
        None => format!("{record} belongs to no goal"),
    }
}

// --- observed ----------------------------------------------------------------------------------

/// The latest explained reading of this goal: never the highest.
fn latest_reading(ledger: &Ledger, goal: &str, rule: &DoneRule) -> Result<Found<(String, f64)>> {
    let judge: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT id, state FROM judge WHERE goal = ?1 \
             ORDER BY state IN ('superseded','rejected'), version DESC LIMIT 1",
            [goal],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, state)) = judge.filter(|(_, s)| s == "superseded" || s == "rejected") {
        return Ok(Err(format!(
            "judge {id} is {state}, and its rule with it; adopt a plan first"
        )));
    }
    let mut why = format!("no explained reading of {} is recorded yet", rule.metric);
    let mut latest = None;
    for (id, weighed) in weigh_readings(ledger, goal, rule, None)? {
        match weighed {
            Ok(value) => latest = Some((id, value)),
            Err(reason) => why = reason,
        }
    }
    Ok(latest.ok_or(why))
}

/// The explained readings of the metric that are not another goal's, oldest first, or the one
/// reading that is asked for.
///
/// A reading belongs to the goal of its action, else to the goal it names, else to the only goal
/// whose rule reads that metric.
fn weigh_readings(
    ledger: &Ledger,
    goal: &str,
    rule: &DoneRule,
    only: Option<&str>,
) -> Result<Vec<(String, Found<f64>)>> {
    struct Row {
        id: String,
        metric: String,
        value: f64,
        unexplained: bool,
        goal: Option<String>,
    }
    let conn = ledger.connection();
    let mut stmt = conn.prepare(
        "SELECT o.id, o.metric, o.value, o.unexplained, a.goal \
         FROM observation o LEFT JOIN action a ON a.id = o.action OR a.outside_id = o.action \
         WHERE o.id = ?1 OR (?1 IS NULL AND o.metric = ?2 AND o.unexplained = 0) \
         GROUP BY o.id ORDER BY o.read_at, o.rowid",
    )?;
    let mut rows: Vec<Row> = stmt
        .query_map(params![only, rule.metric], |r| {
            Ok(Row {
                id: r.get(0)?,
                metric: r.get(1)?,
                value: r.get(2)?,
                unexplained: r.get(3)?,
                goal: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut is_shared = false;
    if rows.iter().any(|o| o.goal.is_none()) {
        // The view does not keep the goal that a reading names.
        for ev in ledger.all_events()? {
            let text = |key: &str| ev.data.get(key).and_then(|v| v.as_str());
            if ev.event_type != "observation.recorded" || text("goal").is_none() {
                continue;
            }
            let named = rows.iter_mut().find(|o| Some(o.id.as_str()) == text("id"));
            if let Some(o) = named.filter(|o| o.goal.is_none()) {
                o.goal = text("goal").map(str::to_string);
            }
        }
        for other in goals_but(ledger, goal)? {
            let other_rule = load_charter(ledger, &other).ok().and_then(|c| c.3);
            is_shared |= other_rule.is_some_and(|r| r.metric == rule.metric);
        }
    }

    let mut out = Vec::new();
    for o in rows {
        let id = &o.id;
        let weighed = match &o.goal {
            Some(other) if other != goal => {
                if only.is_none() {
                    continue;
                }
                Err(of_another_goal(id, Some(other), goal))
            }
            _ if o.metric != rule.metric => {
                Err(format!("{id} reads {}, not {}", o.metric, rule.metric))
            }
            _ if o.unexplained => Err(format!("{id} is not explained by an action of ours")),
            None if is_shared => Err(format!(
                "{id} names no goal, and more than one goal reads {}",
                rule.metric
            )),
            _ => Ok(o.value),
        };
        out.push((o.id, weighed));
    }
    Ok(out)
}

fn goals_but(ledger: &Ledger, goal: &str) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT id FROM goal WHERE id <> ?1")?;
    let ids = stmt
        .query_map([goal], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}
