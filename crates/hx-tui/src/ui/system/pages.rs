//! What each page says: its sentence, what explains it, and its rows.

use ratatui::layout::Rect;

use hx_core::StrategistMode;

use super::{checks, most_legs, plans, share, Does, Page, Row};
use crate::actions::Act;
use crate::app::{App, Intent};
use crate::data::{Goal, Slot};
use crate::text::{capital, count, plain, span, worth};
use crate::theme;
use crate::ui::held_up;

struct Controls {
    running: bool,
    paused: bool,
    draining: bool,
    /// Seconds left on the lease.
    lease: Option<f64>,
}

fn controls(app: &App) -> Controls {
    let c = app.snap.status.as_ref().map(|s| &s.controls);
    let end = c.and_then(|c| crate::landscape::epoch(c.lease_expires_at.as_ref()?));
    Controls {
        running: c.is_some_and(|c| c.supervisor_running),
        paused: c.is_some_and(|c| c.paused),
        draining: c.is_some_and(|c| c.draining),
        lease: end.map(|t| t - app.now()).filter(|left| *left > 0.0),
    }
}

/// Where the row with this id was drawn.
pub fn place(app: &App, id: &str) -> Option<Rect> {
    let mut hits = app.hits().iter();
    let hit = hits.find(|(_, i)| matches!(i, Intent::Select(row) if row == id));
    hit.map(|(at, _)| *at)
}

// ------------------------------------------------------------------ the sentence

pub fn sentence(app: &App, page: &Page) -> String {
    let c = controls(app);
    match page {
        Page::Front => front(app, &c),
        Page::Lease => match c.lease {
            Some(left) => format!("The lease ends in {}.", span(left)),
            None => "There is no lease, so no leg may start.".to_string(),
        },
        Page::Work if app.is_stopped() => "Everything is stopped.".to_string(),
        Page::Work if c.draining => "The swarm is draining: no new leg starts.".to_string(),
        Page::Work if c.paused => "You paused the swarm: no new leg starts.".to_string(),
        Page::Work => "The swarm is not paused.".to_string(),
        Page::Plans if app.snap.slots.is_empty() => {
            "No plan is set up. hx slot add puts one here.".to_string()
        }
        Page::Plans => format!("{}.", free_plans(app).replacen(" are", " plans are", 1)),
        Page::Plan(id) => plans::sentence(app, id),
        Page::Rules => match (app.snap.fleet.auto_balance, app.snap.rules.is_empty()) {
            (false, _) => "Only these rules send a question to a plan.",
            (_, true) => "Each question goes to the freest plan. hx route adds a rule.",
            _ => "Each question goes to the freest plan, except these.",
        }
        .to_string(),
        Page::Legs => {
            let max = app.snap.fleet.max_total_legs as usize;
            let now = match app.snap.working() {
                0 => "none".to_string(),
                n => n.to_string(),
            };
            format!("Up to {} at once, {now} at work now.", count(max, "leg"))
        }
        Page::Instrument => match instrument(app) {
            (false, "trusted") => "Measuring can be trusted.".to_string(),
            (true, _) if is_drifting(app) => {
                "Measuring drifts, so nothing is accepted.".to_string()
            }
            (_, words) => format!("{}.", capital(words)),
        },
        Page::Strategist if app.snap.goal.is_none() => {
            "There is no goal yet, so the strategist has nothing to do.".to_string()
        }
        Page::Strategist => format!(
            "The strategist is {}.",
            strategist(app).replace(',', " and")
        ),
        Page::Checks => checks::sentence(app),
        Page::Confirmed => {
            let n = app.snap.doctor.len() - checks::open(app).len();
            format!("{} confirmed.", count(n, "check"))
        }
        Page::Check(id) => checks::find(app, id).map_or(String::new(), checks::answer),
    }
}

/// Can the swarm work, and if not, what is there to do.
fn front(app: &App, c: &Controls) -> String {
    let Some(why) = held_up(app) else {
        return if is_drifting(app) {
            "The swarm can work, but measuring drifts and nothing is accepted."
        } else {
            "The swarm can work."
        }
        .to_string();
    };
    let way = if app.is_stopped() {
        "S clears it."
    } else if !c.running {
        "No hx command starts it yet."
    } else if c.paused || c.draining {
        "Resume it under Work."
    } else if c.lease.is_none() {
        "Renew the lease below."
    } else if why.starts_with("Every plan rests") {
        "It goes on by itself then."
    } else if app.snap.slots.iter().any(|s| s.slot.enabled) {
        "Open Plans to see why."
    } else {
        "Turn one on under Plans."
    };
    format!("{why}. {way}")
}

/// What explains the sentence, where it needs it.
pub fn detail(app: &App, page: &Page) -> String {
    match page {
        Page::Plan(id) => {
            plans::slot(app, id).map_or(String::new(), |s| plans::standing(app, s).help)
        }
        Page::Check(id) => checks::find(app, id).map_or(String::new(), checks::help),
        Page::Instrument => {
            let Some(status) = &app.snap.status else {
                return String::new();
            };
            let card = status
                .card
                .freeze_reason
                .iter()
                .filter(|_| status.card.frozen);
            let mut lines: Vec<String> = card.map(|why| capital(why)).collect();
            for g in status.goals.iter().filter(|g| g.judge_frozen) {
                let why = g.judge_freeze_reason.as_deref().unwrap_or("it drifts");
                lines.push(format!("The judge of {} is paused: {why}", g.goal_id));
            }
            lines.join("\n")
        }
        _ => String::new(),
    }
}

// ------------------------------------------------------------------ the rows

pub fn rows(app: &App, page: &Page) -> Vec<Row> {
    let c = controls(app);
    let goal = app.snap.goal.as_ref();
    match page {
        Page::Front => front_rows(app, &c),
        Page::Lease => lease_rows(app, &c),
        Page::Work if app.is_stopped() => {
            vec![Row::new("#clear", "Clear the stop", "", Does::ClearStop)]
        }
        Page::Work => work_rows(&c),
        Page::Plans => plans::rows(app),
        Page::Plan(id) => plans::slot(app, id).map_or(Vec::new(), |s| plan_rows(app, s)),
        Page::Rules => rule_rows(app),
        Page::Legs => {
            let dial = format!("‹ {} ›", most_legs(app));
            vec![Row::new("#most", "Legs at once", dial, Does::Legs)]
        }
        Page::Instrument => version_row(app).into_iter().collect(),
        Page::Strategist => goal.map_or(Vec::new(), |g| strategist_rows(app, g, &c)),
        Page::Checks => checks::rows(app),
        Page::Confirmed => checks::confirmed(app),
        Page::Check(_) => Vec::new(),
    }
}

fn front_rows(app: &App, c: &Controls) -> Vec<Row> {
    let open = |id, title, value: String, page| Row::new(id, title, value, Does::Open(page));
    let (work, work_tone) = if app.is_stopped() {
        ("stopped", Some(theme::STOP))
    } else if c.draining {
        ("draining", Some(theme::SIGNAL))
    } else if c.paused {
        ("paused", Some(theme::SIGNAL))
    } else if held_up(app).is_none() {
        ("new legs may start", None)
    } else {
        ("not paused", None)
    };
    let lease = c
        .lease
        .map_or("none".to_string(), |s| format!("{} left", span(s)));
    // Nearly over, or over: it is the owner's turn.
    let ending = c.lease.is_none_or(|left| left < 3600.0);
    let (wrong, words) = instrument(app);
    let partner = match app.snap.goal {
        Some(_) => strategist(app),
        None => "no goal yet",
    };
    // Rest ends by itself. Anything else that keeps every plan back is for the owner.
    let rests = app.snap.slots.iter().any(|s| s.rests_until().is_some());
    let stuck = plans::free(app) == 0 && !rests;
    vec![
        open("#lease", "Lease", lease, Page::Lease).tone(ending.then_some(theme::SIGNAL)),
        open("#work", "Work", work.to_string(), Page::Work).tone(work_tone),
        open("#plans", "Plans", free_plans(app), Page::Plans).tone(stuck.then_some(theme::SIGNAL)),
        open(
            "#legs",
            "Legs at once",
            app.snap.fleet.max_total_legs.to_string(),
            Page::Legs,
        ),
        open(
            "#instrument",
            "Measuring",
            words.to_string(),
            Page::Instrument,
        )
        .tone(wrong.then_some(theme::STOP)),
        open(
            "#strategist",
            "Strategist",
            partner.to_string(),
            Page::Strategist,
        ),
        checks::front(app),
    ]
}

fn free_plans(app: &App) -> String {
    format!("{} of {} are ready", plans::free(app), app.snap.slots.len())
}

fn lease_rows(app: &App, c: &Controls) -> Vec<Row> {
    let hours = app.system.hours;
    // A new lease takes the place of the old one, also when it is shorter.
    let cut = c
        .lease
        .is_some_and(|left| (hours * 3600) as f64 + 60.0 < left);
    let word = if cut { "cut to  " } else { "" };
    let mut rows = vec![Row::new(
        "#hours",
        "New lease",
        format!("{word}‹ {hours} h ›"),
        Does::Hours,
    )];
    if c.lease.is_some() {
        rows.push(Row::new("#end", "End it now", "", Does::Arm(Act::EndLease)));
    }
    rows
}

fn work_rows(c: &Controls) -> Vec<Row> {
    let row = |id, title, act| Row::new(id, title, "", Does::Arm(act));
    let first = if c.paused || c.draining {
        row("#resume", "Resume", Act::Resume)
    } else {
        row("#pause", "Pause", Act::Pause)
    };
    vec![first]
}

fn plan_rows(app: &App, slot: &Slot) -> Vec<Row> {
    let id = slot.slot.slot_id.clone();
    let limit = format!("‹ {:.0} % ›", share(app, &id));
    let on = !slot.slot.enabled;
    let turn = if on { "Turn it on" } else { "Turn it off" };
    vec![
        Row::new("#limit", "Your limit", limit, Does::Share(id.clone())),
        Row::new("#switch", turn, "", Does::Arm(Act::SlotOn { slot: id, on })),
    ]
}

fn target(rule: &hx_core::RoutingRule) -> String {
    let family = rule.preferred_family.as_ref().map(|f| format!("any {f}"));
    let parts = [&rule.preferred_slot, &family, &rule.preferred_model];
    let parts: Vec<&str> = parts.into_iter().flatten().map(String::as_str).collect();
    if parts.is_empty() {
        "the freest slot".to_string()
    } else {
        parts.join(" / ")
    }
}

fn rule_rows(app: &App) -> Vec<Row> {
    let one = |r: &hx_core::RoutingRule| {
        let mut title = match r.question_kind.as_str() {
            "*" => "Every question".to_string(),
            kind => capital(&plain(kind)),
        };
        title += &r
            .tag
            .as_ref()
            .map_or(String::new(), |t| format!(", tagged {t}"));
        title += &r
            .goal
            .as_ref()
            .map_or(String::new(), |g| format!(", for {g}"));
        let value = match (r.enabled, r.fallback.as_str()) {
            (false, _) => "off".to_string(),
            (_, "wait") => format!("{}, or it waits", target(r)),
            _ => target(r),
        };
        Row::new(&r.rule_id, &title, value, Does::Nothing)
    };
    app.snap.rules.iter().map(one).collect()
}

// ------------------------------------------------------------------ the instrument

fn is_drifting(app: &App) -> bool {
    app.snap.status.as_ref().is_some_and(|s| s.card.frozen)
}

/// Is something wrong with it, and how it stands in words.
fn instrument(app: &App) -> (bool, &'static str) {
    let goals = || app.snap.status.iter().flat_map(|s| &s.goals);
    if is_drifting(app) {
        (true, "drifting, nothing is accepted")
    } else if goals().any(|g| g.judge_frozen) {
        (true, "a judge is paused")
    } else if app.snap.landscape.noise.is_none() {
        (false, "nothing measured yet")
    } else if goals()
        .any(|g| g.judge_kind.as_deref() == Some("pairwise") && g.judge_trust.is_none())
    {
        (false, "not checked against your taste yet")
    } else {
        (false, "trusted")
    }
}

/// What every build is compared with. Its page has the pieces it carries.
fn version_row(app: &App) -> Option<Row> {
    let base = app.snap.bases.last()?;
    let gain = base
        .verdict
        .as_ref()
        .is_some_and(|v| v.outcome == "accepted");
    let value = match &base.verdict {
        _ if base.sealed => "sealed".to_string(),
        Some(v) => format!("{} as a whole", worth(&v.origin, v.mean, v.unit.as_deref())),
        None => "never measured whole".to_string(),
    };
    let opens = Does::Record(base.id.clone());
    let row = Row::new(&base.id, "Current version", value, opens);
    Some(row.tone(gain.then_some(theme::GAIN)))
}

// ------------------------------------------------------------------ the strategist

fn strategist(app: &App) -> &'static str {
    match (app.snap.strategist.enabled, app.snap.strategist.mode) {
        (false, _) => "off",
        (_, StrategistMode::File) => "on, files questions itself",
        _ => "on, asks you first",
    }
}

fn strategist_rows(app: &App, goal: &Goal, c: &Controls) -> Vec<Row> {
    let s = &app.snap.strategist;
    let goal = goal.id.clone();
    let on = !s.enabled;
    let (ask, mode) = match s.mode {
        StrategistMode::File => ("Have it ask you first", StrategistMode::Propose),
        _ => ("Let it file questions itself", StrategistMode::File),
    };
    let turn = if on { "Turn it on" } else { "Turn it off" };
    let fresh = Act::StrategistRestart {
        goal: goal.clone(),
        provider: s.provider.clone(),
    };
    // A fresh start needs the ledger, and a running harness holds it.
    let (when, fresh) = match c.running {
        true => ("not while it runs", Does::Nothing),
        false => ("", Does::Arm(fresh)),
    };
    let change = Act::StrategistMode {
        goal: goal.clone(),
        mode,
    };
    vec![
        Row::new("#turn", turn, "", Does::Arm(Act::StrategistOn { goal, on })),
        Row::new("#mode", ask, "", Does::Arm(change)),
        Row::new("#fresh", "Fresh start", when, fresh),
    ]
}
