//! The first screen of a goal with no hill to draw: how far is it from done, and what is still
//! to do? One sentence, a bar where the distance was read, and one list.
//!
//! The words come from the goal's own judge and from where each result comes, never from the name
//! of a pack.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::app::{App, View};
use crate::data::{Goal, Leg, Plan};
use crate::kit::{bar, ink, level, line, paragraph};
use crate::text::{capital, count, number, plain, worth};
use crate::theme;
use crate::ui::legs::who;
use crate::ui::{headline, list, page, travel, Entry, Hint, Item};

/// Without a goal the landscape says how to set one, and with one hill it has something to show.
pub fn is_shown(app: &App) -> bool {
    app.snap.goal.is_some() && !app.snap.landscape.has_hills()
}

pub fn hints(app: &App) -> Vec<Hint> {
    match app.range.cursor.id() {
        Some(_) => vec![("↑↓", "choose"), ("⏎", "open")],
        None => vec![],
    }
}

/// A plan is read where it can be chosen. Anything else has a page.
fn open(app: &mut App, id: &str) {
    if app.snap.plans.iter().any(|p| p.id == id) {
        app.go(View::Decide);
    } else {
        app.open(id);
    }
}

pub fn select(app: &mut App, id: &str) {
    if app.range.cursor.id() == Some(id) {
        open(app, id);
    } else {
        app.range.cursor.select(id);
    }
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    if key.code == KeyCode::Enter {
        if let Some(id) = app.range.cursor.id().map(str::to_string) {
            open(app, &id);
        }
        return true;
    }
    let Some(by) = travel(key.code, 10) else {
        return false;
    };
    let entries = app.snap.goal.as_ref().map_or(Vec::new(), |g| rows(app, g));
    let ids: Vec<&str> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Item(i) => Some(i.id.as_str()),
            Entry::Heading(_) => None,
        })
        .collect();
    app.range.cursor.step(&ids, by);
    true
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let Some(goal) = app.snap.goal.clone() else {
        return;
    };
    let page = page(area);
    let entries = rows(app, &goal);
    let mut rest = headline(buf, page, &sentence(app, &goal));
    if area.height > 12 {
        let under = level(page, rest.y - page.y - 1, 1);
        line(buf, under, 0, &goal.statement, ink(theme::FAINT));
        rest = level(rest, 1, rest.height);
    }
    if let Some(share) = share(&goal) {
        bar(buf, level(rest, 0, 1), share, None, theme::INK);
        rest = level(rest, 2, rest.height);
        // Everything that is counted is there. What is left to look at is what no check counts.
        if share >= 1.0 && goal.state == "active" && !goal.blind.is_empty() {
            let words = format!("No check sees this: {}", goal.blind.join(" "));
            let used = paragraph(buf, rest, 0, 0, &words, ink(theme::INK));
            rest = level(rest, used as u16 + 1, rest.height);
        }
    }
    let mut cursor = std::mem::take(&mut app.range.cursor);
    list(app, buf, rest, &entries, &mut cursor);
    app.range.cursor = cursor;
}

/// How much of the way is behind, where more is better and somebody read it.
fn share(goal: &Goal) -> Option<f64> {
    let done = goal.done.as_ref()?;
    let climbs = matches!(done.op.as_str(), ">=" | ">" | "==") && done.value > 0.0;
    let share = goal.readings.last().filter(|_| climbs)?.1 / done.value;
    Some(share.clamp(0.0, 1.0))
}

fn sentence(app: &App, goal: &Goal) -> String {
    match goal.state.as_str() {
        "done" => return "This goal is done.".to_string(),
        "ended" => return "This goal has ended.".to_string(),
        "stopped" => return "You stopped this goal.".to_string(),
        _ => {}
    }
    let tried = app.snap.landscape.noise.is_some();
    if goal.state == "draft" && !tried {
        let designs = |l: &&Leg| {
            let asked = goal.questions.iter();
            l.is_live()
                && asked
                    .filter(|q| q.kind == "measure-design")
                    .any(|q| l.question.as_deref() == Some(&q.id))
        };
        return match (
            plans(app, goal).count(),
            app.snap.legs.iter().filter(designs).count(),
        ) {
            (0, 0) => "Nobody has worked out yet how to tell when this is done.".to_string(),
            (0, 1) => "1 agent is working out how to tell when this is done.".to_string(),
            (0, n) => format!("{n} agents are working out how to tell when this is done."),
            (1, _) => "A plan to tell when this is done waits for your yes.".to_string(),
            (n, _) => format!("{n} plans to tell when this is done wait: pick one."),
        };
    }
    match goal.judge.as_deref() {
        Some("proposed" | "building") if !tried => {
            return "The judge is being built. Nothing counts before you lock it.".to_string();
        }
        Some("tested") if !tried => {
            return "The judge is ready. Nothing counts before you lock it.".to_string();
        }
        _ => {}
    }
    if let Some(words) = distance(app, goal) {
        return words;
    }
    if let Some((n, of)) = goal.preferred {
        let pairs = count(of, "blind pair");
        return format!("You preferred the newest version in {n} of {pairs}.");
    }
    let (open, kept) = parts(app, goal);
    match (kept.len(), open.len()) {
        (0, 0) => "Nothing has been tried yet.".to_string(),
        (0, n) => format!("Nothing is kept yet, {} to try.", count(n, "thing")),
        (k, 0) => format!("{k} kept so far, nothing left to try."),
        (k, n) => format!("{k} kept so far, {n} to try."),
    }
}

fn plans<'a>(app: &'a App, goal: &'a Goal) -> impl Iterator<Item = &'a Plan> {
    app.snap.plans.iter().filter(|p| p.goal == goal.id)
}

/// `2,519 subscribers, 2,481 to go.` or `Best version: 4 of the 6 checks you asked for, 3 more since you
/// left.`
fn distance(app: &App, goal: &Goal) -> Option<String> {
    let (done, now) = (goal.done.as_ref()?, goal.readings.last()?.1);
    let (name, asked) = (plain(&done.metric), number(done.value));
    let is_count = now.fract() == 0.0 && done.value.fract() == 0.0 && done.value > 1.0;
    let climbs = matches!(done.op.as_str(), ">=" | "==") && now <= done.value;
    if let Some(unit) = goal.unit.as_ref().filter(|_| is_count && climbs) {
        let so_far = format!(
            "Best version: {} of the {asked} {} you asked for",
            number(now),
            plain(unit)
        );
        if now >= done.value {
            return Some(format!("{so_far}. Only you can say that it is done."));
        }
        let mut old = goal.readings.iter().rev();
        let before = old.find(|r| app.seen.is_some_and(|seen| r.0 <= seen));
        let since = match before.map_or(0.0, |b| now - b.1) {
            more if more > 0.0 => format!(", {} more since you left", number(more)),
            _ => String::new(),
        };
        return Some(format!("{so_far}{since}."));
    }
    let left = done.value - now;
    Some(match done.op.as_str() {
        ">=" | ">" | "==" if left > 0.0 => {
            format!("{} {name}, {} to go.", number(now), number(left))
        }
        ">=" | ">" => format!("{} {name}: you asked for {asked}.", number(now)),
        "<=" | "<" => format!("{} {name}: you asked for at most {asked}.", number(now)),
        _ => format!("{} {name}: you asked for exactly {asked}.", number(now)),
    })
}

/// What is still to try, and what was kept. What failed is in the feed.
fn parts(app: &App, goal: &Goal) -> (Vec<Item>, Vec<Item>) {
    let (mut open, mut kept): (Vec<Item>, Vec<Item>) = (Vec::new(), Vec::new());
    for q in &goal.questions {
        let mut legs = app
            .snap
            .legs
            .iter()
            .filter(|l| l.question.as_ref() == Some(&q.id));
        let mut item = Item {
            id: q.id.clone(),
            title: capital(&q.statement),
            ..Item::default()
        };
        if q.state == "closed" {
            let gain = legs
                .filter(|l| !l.sealed)
                .flat_map(|l| &l.verdicts)
                .find(|v| v.outcome == "accepted");
            if let Some(v) = gain {
                item.value = worth(&v.origin, v.mean, v.unit.as_deref());
                item.tone = Some(theme::GAIN);
                kept.push(item);
            }
            continue;
        }
        // Blind twins ask the same thing: one row, and how many are on it.
        if let Some(twin) = open.iter_mut().find(|i| i.title == item.title) {
            let on: usize = twin
                .value
                .split(' ')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
            twin.value = count(on + 1, "agent");
            continue;
        }
        item.value = match (q.state.as_str(), legs.find(|l| l.is_live())) {
            (_, Some(leg)) => who(app, leg),
            ("blocked", None) => "held back".to_string(),
            _ => "waits".to_string(),
        };
        open.push(item);
    }
    (open, kept)
}

fn rows(app: &App, goal: &Goal) -> Vec<Entry> {
    let (open, kept) = parts(app, goal);
    let mut out = Vec::new();
    if plans(app, goal).next().is_some() {
        out.push(Entry::Heading("For you".to_string()));
    }
    for p in plans(app, goal) {
        let by = p
            .family
            .as_deref()
            .map_or(String::new(), |f| format!(", by {f}"));
        out.push(Entry::Item(Item {
            id: p.id.clone(),
            title: format!("Read plan {}{by}", p.id),
            value: "waits for your yes".to_string(),
            ..Item::default()
        }));
    }
    for (name, items) in [("To do", open), ("Kept", kept)] {
        if !items.is_empty() {
            out.push(Entry::Heading(name.to_string()));
            out.extend(items.into_iter().map(Entry::Item));
        }
    }
    out
}
