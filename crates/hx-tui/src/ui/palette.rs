//! Find or do anything: one line to type in, one list under it. What can be done comes first,
//! then the pools and the records of the ledger.
//!
//! Nothing is written from here. A choice that writes is armed, and the footer then says what
//! Enter will do.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use hx_bench::owner_decisions::MOST_LEGS;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::decide::proposal_title;
use super::record::front;
use crate::actions::Act;
use crate::app::{App, Intent, Overlay, View};
use crate::composer::Composer;
use crate::kit::{self, bold, column, ink, level, line, row, Cursor};
use crate::landscape::Fact;
use crate::text::{capital, count, plain, signed, worth};
use crate::theme;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub query: Composer,
    /// The chosen line, by its place in the list.
    cursor: Cursor,
}

/// What choosing a line does.
#[derive(Debug, Clone, PartialEq)]
enum Do {
    Go(View),
    Pool(String),
    Open(String),
    Arm(Box<Act>),
    Press(char),
    Demo,
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    words: String,
    /// Other words that find it. Never shown.
    also: &'static str,
    /// Its number, its kind or its key.
    value: String,
    tone: Option<Color>,
    what: Do,
}

/// A key no keyboard has: a click on the n-th visible line.
const CLICK: u8 = 100;
/// Lines that show.
const ROOM: u16 = 10;

/// Puts away the text being typed, as a draft, so the next Enter cannot send it.
pub(super) fn stop_typing(app: &mut App) {
    if app.composer.is_some() {
        let over = std::mem::take(&mut app.overlays);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.overlays = over;
    }
}

/// Arms an act from an overlay. The footer has to be in sight and Enter has to reach it.
pub(super) fn arm(app: &mut App, act: Act) {
    stop_typing(app);
    app.overlays.clear();
    app.arm(act);
}

/// What can be done now, then where one can go.
fn things_to_do(app: &App) -> Vec<Entry> {
    let mut list = Vec::new();
    let mut add = |words: &str, also: &'static str, what: Do| {
        let value = match &what {
            Do::Press(key) => key.to_string(),
            Do::Go(view) => (*view as usize + 1).to_string(),
            _ => String::new(),
        };
        list.push(Entry {
            words: words.to_string(),
            also,
            value,
            tone: None,
            what,
        });
    };
    let arm = |act: Act| Do::Arm(Box::new(act));
    let snap = &app.snap;
    if !snap.initialized {
        add("Open the demo", "try look", Do::Demo);
    }
    let controls = snap.status.as_ref().map(|s| &s.controls);
    add(
        "Lease for 12 h: legs may start",
        "extend run permission",
        arm(Act::Lease { hours: 12 }),
    );
    let lease = controls.and_then(|c| c.lease_remaining_secs);
    if lease.is_some_and(|s| s > 0) {
        add("End the lease: no leg starts", "off", arm(Act::EndLease));
    }
    if controls.is_some_and(|c| c.paused || c.draining) {
        let words = "Resume: new legs may start";
        add(words, "unpause continue go", arm(Act::Resume));
    } else {
        let words = "Pause: legs at work go on, none starts";
        add(words, "hold wait", arm(Act::Pause));
        let words = "Drain: finish what runs, then rest";
        add(words, "wind down", arm(Act::Drain));
    }
    if app.is_stopped() {
        add("Clear the stop", "resume restart unstop", Do::Press('S'));
    } else {
        add("Stop everything", "kill halt end emergency", Do::Press('S'));
    }
    if let Some(goal) = snap.goal.as_ref().map(|g| g.id.clone()) {
        let on = !snap.strategist.enabled;
        let words = format!("Turn the strategist {}", if on { "on" } else { "off" });
        let also = "partner enable disable";
        add(&words, also, arm(Act::StrategistOn { goal, on }));
    }
    if snap.initialized {
        let now = snap.fleet.max_total_legs;
        let fits = 1..=MOST_LEGS.max(now);
        for (max, words) in [
            (now.saturating_add(1), "more"),
            (now.saturating_sub(1), "fewer"),
        ] {
            if fits.contains(&max) {
                let legs = count(max as usize, "leg");
                let words = format!("Allow {legs}, one {words} than now");
                add(
                    &words,
                    "fleet size parallel at once",
                    arm(Act::Fleet { max }),
                );
            }
        }
        for s in &snap.slots {
            let (slot, on) = (s.slot.slot_id.clone(), !s.slot.enabled);
            let words = format!("Turn {slot} {}", if on { "on" } else { "off" });
            add(
                &words,
                "plan slot subscription",
                arm(Act::SlotOn { slot, on }),
            );
        }
        for view in View::ALL {
            let also = match view {
                View::Range => "range pools map cockpit home",
                View::Feed => "news results history",
                View::Decide => "proposals approvals rate pairs",
                View::Strategist => "talk notebook",
                View::Legs => "sessions debrief",
                View::System => "plans quota doctor routes",
            };
            add(view.label(), also, Do::Go(view));
        }
    }
    add("All the keys", "help words glossary", Do::Press('?'));
    add("Messages", "log history", Do::Press('!'));
    add("Read the ledger again", "refresh reload", Do::Press('r'));
    add("Leave", "quit exit close", Do::Press('q'));
    list
}

/// Pools and records. Only what a view may show: nothing under embargo has a line here except
/// the leg itself, as sealed.
fn records(app: &App) -> Vec<Entry> {
    let snap = &app.snap;
    let land = &snap.landscape;
    let mut list = Vec::new();
    let mut add = |words: String, value: String, tone: Option<Color>, what: Do| {
        list.push(Entry {
            words: capital(&words),
            also: "",
            value,
            tone,
            what,
        });
    };
    for pool in &land.pools {
        let what = Do::Pool(pool.key.clone());
        add(plain(&pool.key), "pool".to_string(), None, what);
    }
    for r in land.records.iter().rev() {
        let on = plain(&land.pools[r.pool].key);
        let (words, value, gain) = match &r.fact {
            Fact::Ruled {
                outcome,
                mean,
                origin,
                unit,
                ..
            } => {
                let words = format!("{} on {on}", kit::outcome(outcome));
                (
                    words,
                    worth(origin, *mean, unit.as_deref()),
                    outcome == "accepted",
                )
            }
            Fact::Priced { value, .. } => {
                (format!("the most {on} can give"), signed(*value), false)
            }
            Fact::Closed { killed_by } => {
                let words = format!("closed on {on}: {killed_by}");
                (words, "dead end".to_string(), false)
            }
            Fact::Asked { statement, .. } => (statement.clone(), "question".to_string(), false),
        };
        let tone = gain.then_some(theme::GAIN);
        add(words, value, tone, Do::Open(r.id.clone()));
    }
    let mut named = |words: String, kind: &str, id: &str| {
        add(words, kind.to_string(), None, Do::Open(id.to_string()));
    };
    for leg in &snap.legs {
        let on = leg.pool.as_deref().unwrap_or(&leg.statement);
        let words = if leg.sealed && !leg.is_live() {
            kit::SEALED.to_string()
        } else {
            format!("{} session on {}", leg.family, plain(on))
        };
        named(words, "leg", &leg.id);
    }
    for p in &snap.proposals {
        named(proposal_title(snap, p), "proposal", &p.id);
    }
    for b in &snap.bases {
        named(
            format!("version of {}", count(b.pieces, "piece")),
            "version",
            &b.id,
        );
    }
    for a in &snap.approved {
        named("approved, not sent yet".to_string(), "approval", a.id());
    }
    // Cards and the like. The feed also holds verdicts: those come from the range, which knows
    // which of them are still sealed.
    for item in &snap.feed {
        if matches!(item.kind.as_str(), "card" | "issue" | "observation") {
            named(item.summary.clone(), &item.kind, &item.record_id);
        }
    }
    list
}

/// How well a query fits: every word of it has to be there, best as the start of a word.
fn fit(query: &str, entry: &Entry) -> Option<usize> {
    let best = |text: &str, word: &str| {
        let text = text.to_lowercase();
        let places = text.match_indices(word).map(|(i, _)| {
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
            let starts = edge(text[..i].chars().next_back());
            let ends = edge(text[i + word.len()..].chars().next());
            2 + 2 * usize::from(starts) + usize::from(starts && ends)
        });
        places.max()
    };
    query
        .split_whitespace()
        .map(|word| best(&entry.words, word).or_else(|| best(entry.also, word).map(|n| n - 1)))
        .sum()
}

fn is_id(text: &str) -> bool {
    let digits = text.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    digits.len() < text.len() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// The lines to show, best first.
fn found(app: &App, query: &str) -> Vec<Entry> {
    let query = query.trim().to_lowercase();
    let mut hits = things_to_do(app);
    if query.is_empty() {
        return hits;
    }
    let sift = |list: &mut Vec<Entry>| {
        list.retain(|e| fit(&query, e).is_some());
        list.sort_by_cached_key(|e| std::cmp::Reverse(fit(&query, e)));
    };
    sift(&mut hits);
    let mut more = records(app);
    let named = |e: &Entry| matches!(&e.what, Do::Open(id) if *id == query);
    let own = more.iter().position(named).map(|i| more.remove(i));
    sift(&mut more);
    let asked = is_id(&query) && app.snap.initialized;
    let own = own.or_else(|| {
        // Whether it exists is for its page to say.
        asked.then(|| Entry {
            words: format!("Open {query}"),
            also: "",
            value: "record".to_string(),
            tone: None,
            what: Do::Open(query.clone()),
        })
    });
    own.into_iter().chain(hits).chain(more).collect()
}

fn top(app: &mut App) -> Option<&mut State> {
    match app.overlays.last_mut() {
        Some(Overlay::Palette(s)) => Some(s),
        _ => None,
    }
}

fn choose(app: &mut App, what: Do) {
    app.overlays.pop();
    match what {
        Do::Open(id) => app.open(&id),
        Do::Arm(act) => arm(app, *act),
        Do::Demo => app.demo_wanted = true,
        Do::Go(view) => {
            stop_typing(app);
            app.overlays.clear();
            app.go(view);
        }
        Do::Pool(key) => {
            stop_typing(app);
            app.overlays.clear();
            app.go(View::Range);
            app.range.pool = Some(key);
        }
        Do::Press(key) => {
            stop_typing(app);
            app.overlays.clear();
            app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
        }
    }
}

pub fn key(app: &mut App, key: KeyEvent) {
    let Some(state) = top(app).cloned() else {
        return;
    };
    let hits = found(app, state.query.text());
    let empty = state.query.text().is_empty();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let page = ROOM as isize - 1;
    let by = match key.code {
        KeyCode::Esc => {
            app.overlays.pop();
            return;
        }
        KeyCode::Enter if key.kind != KeyEventKind::Press => return,
        KeyCode::Enter | KeyCode::F(CLICK..) => {
            let at = match key.code {
                KeyCode::F(n) => state.cursor.top + usize::from(n - CLICK),
                _ => state.cursor.index(),
            };
            if let Some(e) = hits.into_iter().nth(at) {
                choose(app, e.what);
            }
            return;
        }
        KeyCode::Down | KeyCode::Tab => 1,
        KeyCode::Char('n') if ctrl => 1,
        KeyCode::Up | KeyCode::BackTab => -1,
        KeyCode::PageDown => page,
        KeyCode::PageUp => -page,
        KeyCode::Home if empty => isize::MIN,
        KeyCode::End if empty => isize::MAX,
        _ => {
            if let Some(s) = top(app) {
                s.query.key(key);
                if s.query.text() != state.query.text() {
                    s.cursor = Cursor::default();
                }
            }
            return;
        }
    };
    if let Some(s) = top(app) {
        s.cursor.step(&places(hits.len()), by);
    }
}

fn places(n: usize) -> Vec<String> {
    (0..n).map(|i| i.to_string()).collect()
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect, state: &State) {
    let hits = found(app, state.query.text());
    let inner = front(app, buf, area, ROOM + 2, "Find or do", "");
    line(buf, inner, 0, "›", bold(theme::INK));
    let ask = column(row(inner, 0), 2, inner.width);
    let blink = app.blink();
    kit::editor(buf, ask, &state.query, blink, "a word, or an id");
    let list = level(inner, 2, inner.height);
    if hits.is_empty() {
        line(buf, list, 0, "Nothing by that name", ink(theme::MUTE));
        return;
    }
    let items = places(hits.len()).into_iter().zip(hits);
    let items: Vec<_> = items
        .map(|(id, e)| {
            super::Entry::Item(super::Item {
                id,
                title: e.words,
                value: e.value,
                tone: e.tone,
                ..super::Item::default()
            })
        })
        .collect();
    let mut cursor = state.cursor.clone();
    let list = column(list, 0, list.width - 1);
    super::list(app, buf, list, &items, &mut cursor);
    for y in 0..(list.height as usize).min(items.len()) {
        // A click chooses at once: this list belongs to no view that could select in it.
        let click = Intent::Press(KeyCode::F(CLICK + y as u8));
        app.hit(row(list, y as u16), click);
    }
    if let Some(s) = top(app) {
        s.cursor = cursor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_counts_and_the_start_of_a_word_beats_its_middle() {
        let score = |query: &str, words: &str| {
            let entry = Entry {
                words: words.to_string(),
                also: "hold",
                value: String::new(),
                tone: None,
                what: Do::Demo,
            };
            fit(query, &entry)
        };
        assert!(score("pause", "Pause: no leg starts") > score("pause", "Unpause"));
        assert!(score("tiling cache", "Cache tiling").is_some());
        assert!(score("cache legs", "Cache tiling").is_none());
        assert!(score("hold", "Pause") < score("hold", "Hold"));
        assert!(score("日本", "a 日本 b").is_some());
    }

    #[test]
    fn an_id_is_letters_then_digits() {
        assert!(is_id("v1") && is_id("pr12"));
        assert!(!is_id("v") && !is_id("12") && !is_id("v1x") && !is_id(""));
    }
}
