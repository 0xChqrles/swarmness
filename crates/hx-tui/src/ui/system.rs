//! Can the swarm work right now, and if not, what does the owner do?
//!
//! One sentence and one short list. Enter opens a row in the same place, as a page of its own with
//! again a sentence and a list, whose rows are the controls. What a row changes is armed first,
//! and done by the next Enter.

mod checks;
mod pages;
mod plans;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use hx_bench::owner_decisions::MOST_LEGS;

pub use self::plans::free as ready_plans;

use crate::actions::Act;
use crate::app::{App, Intent};
use crate::kit::{column, ink, level, line, paragraph, Cursor};
use crate::text::width;
use crate::theme;
use crate::ui::{headline, list, page, travel, Entry, Hint, Item};
use crate::viz::digits;

/// Hours a lease can be set to.
const LEASES: [i64; 6] = [2, 4, 8, 12, 24, 48];
const SHARE_STEP: f64 = 5.0;
/// A value stands close enough to its name to be read with it.
const WIDE: u16 = 64;

#[derive(Debug, Clone, PartialEq)]
enum Page {
    Front,
    Lease,
    Work,
    Plans,
    Plan(String),
    Rules,
    Legs,
    Instrument,
    Strategist,
    Checks,
    Confirmed,
    Check(String),
}

/// What Enter does on a row, or left and right on its value.
#[derive(Debug, Clone, PartialEq)]
enum Does {
    Open(Page),
    Arm(Act),
    /// The page of a record.
    Record(String),
    ClearStop,
    Hours,
    Share(String),
    Legs,
    Nothing,
}

struct Row {
    item: Item,
    does: Does,
}

impl Row {
    fn new(id: &str, title: &str, value: impl Into<String>, does: Does) -> Self {
        let item = Item {
            id: id.to_string(),
            title: title.to_string(),
            value: value.into(),
            ..Item::default()
        };
        Self { item, does }
    }

    fn tone(mut self, tone: Option<ratatui::style::Color>) -> Self {
        self.item.tone = tone;
        self
    }
}

/// The pages open one behind the other, each with its own place in its list.
#[derive(Debug, Clone)]
pub struct State {
    path: Vec<(Page, Cursor)>,
    /// Length of the lease the owner would start.
    hours: i64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            path: vec![(Page::Front, Cursor::default())],
            hours: 12,
        }
    }
}

impl State {
    fn page(&self) -> &Page {
        self.path.last().map_or(&Page::Front, |(page, _)| page)
    }

    fn cursor(&mut self) -> &mut Cursor {
        let last = self.path.len() - 1;
        &mut self.path[last].1
    }
}

// ------------------------------------------------------------------ keys

/// The row in front, found again by its id, or the one that took its place.
fn chosen(app: &App) -> Option<Row> {
    let mut rows = pages::rows(app, app.system.page());
    let mut cursor = app.system.path.last()?.1.clone();
    let ids: Vec<&str> = rows.iter().map(|r| r.item.id.as_str()).collect();
    cursor.follow(&ids);
    (cursor.index() < rows.len()).then(|| rows.swap_remove(cursor.index()))
}

pub fn hints(app: &App) -> Vec<Hint> {
    let mut list = Vec::new();
    if app.is_stopped() {
        list.push(("S", "clear the stop"));
    }
    if pages::rows(app, app.system.page()).len() > 1 {
        list.push(("↑↓", "choose"));
    }
    match chosen(app).map(|r| r.does) {
        Some(Does::Open(_) | Does::Record(_)) => list.push(("⏎", "open")),
        Some(Does::Arm(_)) => list.push(("⏎", "do it")),
        Some(Does::Hours) => list.extend([("←→", "change"), ("⏎", "start")]),
        Some(Does::Share(_) | Does::Legs) => list.push(("←→", "change")),
        _ => {}
    }
    if app.system.path.len() > 1 {
        list.push(("esc", "back"));
    }
    list.truncate(3);
    list
}

pub fn focused(app: &App) -> Option<String> {
    match app.system.page() {
        Page::Plan(id) | Page::Check(id) => Some(id.clone()),
        _ => chosen(app)
            .map(|r| r.item.id)
            .filter(|id| !id.starts_with('#')),
    }
}

/// A click on a row chooses it, a second one is Enter.
pub fn select(app: &mut App, id: &str) {
    if chosen(app).is_some_and(|r| r.item.id == id) {
        enter(app);
    } else {
        app.disarm();
        app.system.cursor().select(id);
    }
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    let by = match key.code {
        code if travel(code, 10).is_some() => travel(code, 10).unwrap_or(0),
        KeyCode::Right => return turn(app, 1),
        KeyCode::Left => return turn(app, -1),
        KeyCode::Enter => return enter(app),
        KeyCode::Esc if app.system.path.len() > 1 => {
            app.system.path.pop();
            return true;
        }
        _ => return false,
    };
    let rows = pages::rows(app, app.system.page());
    let ids: Vec<&str> = rows.iter().map(|r| r.item.id.as_str()).collect();
    app.system.cursor().step(&ids, by);
    true
}

fn enter(app: &mut App) -> bool {
    match chosen(app).map(|r| r.does) {
        Some(Does::Open(page)) => {
            app.disarm();
            app.system.path.push((page, Cursor::default()));
        }
        Some(Does::Arm(act)) => app.arm(act),
        Some(Does::Hours) => app.arm(Act::Lease {
            hours: app.system.hours,
        }),
        Some(Does::Record(id)) => app.open(&id),
        Some(Does::ClearStop) => app.ask_to_stop(),
        _ => {}
    }
    true
}

/// One step on the value in front. Back on what is recorded there is nothing to do.
fn turn(app: &mut App, by: i64) -> bool {
    let act = match chosen(app).map(|r| r.does) {
        Some(Does::Hours) => {
            let here = LEASES.iter().position(|h| *h == app.system.hours);
            let next = here.unwrap_or(0) as i64 + by;
            app.system.hours = LEASES[next.clamp(0, LEASES.len() as i64 - 1) as usize];
            Some(Act::Lease {
                hours: app.system.hours,
            })
        }
        Some(Does::Share(slot)) => {
            let steps = share(app, &slot) / SHARE_STEP;
            let to = if by > 0 {
                steps.floor() + 1.0
            } else {
                steps.ceil() - 1.0
            };
            let pct = (to * SHARE_STEP).clamp(0.0, 100.0);
            let is_new = plans::slot(app, &slot).is_some_and(|s| s.slot.share_pct != pct);
            is_new.then_some(Act::SlotShare { slot, pct })
        }
        Some(Does::Legs) => {
            let now = app.snap.fleet.max_total_legs;
            let top = i64::from(MOST_LEGS.max(now));
            let max = (i64::from(most_legs(app)) + by).clamp(1, top) as u32;
            (max != now).then_some(Act::Fleet { max })
        }
        _ => return true,
    };
    app.disarm();
    if let Some(act) = act {
        app.arm(act);
    }
    true
}

/// Share the plan would get: what is armed, or what it has.
fn share(app: &App, id: &str) -> f64 {
    match app.armed.as_ref().map(|a| &a.act) {
        Some(Act::SlotShare { slot, pct }) if slot == id => *pct,
        _ => plans::slot(app, id).map_or(0.0, |s| s.slot.share_pct),
    }
}

fn most_legs(app: &App) -> u32 {
    match app.armed.as_ref().map(|a| &a.act) {
        Some(Act::Fleet { max }) => *max,
        _ => app.snap.fleet.max_total_legs,
    }
}

// ------------------------------------------------------------------ drawing

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let here = app.system.page().clone();
    let mut room = headline(buf, page(area), &pages::sentence(app, &here));
    let detail = pages::detail(app, &here);
    if !detail.is_empty() {
        let lines = paragraph(buf, room, 0, 0, &detail, ink(theme::MUTE)) as u16;
        room = level(room, lines + u16::from(area.height > 12), room.height);
    }
    let mut room = column(room, 0, WIDE);
    match (&here, app.snap.landscape.noise) {
        (Page::Plan(id), _) => {
            let used = plans::windows(app, buf, room, id);
            room = level(room, used, room.height);
        }
        (Page::Instrument, Some(noise)) => {
            let used = error(buf, room, noise);
            room = level(room, used, room.height);
        }
        _ => {}
    }
    let rows = pages::rows(app, &here);
    let entries: Vec<Entry> = rows.iter().map(|r| Entry::Item(r.item.clone())).collect();
    let mut cursor = std::mem::take(app.system.cursor());
    list(app, buf, room, &entries, &mut cursor);
    if here == Page::Plans {
        plans::bars(app, buf, &rows);
    }
    arrows(app, cursor.id().unwrap_or(""), &rows);
    *app.system.cursor() = cursor;
}

/// The usual error of a result, the one number that says how fine the instrument sees.
fn error(buf: &mut Buffer, area: Rect, noise: f64) -> u16 {
    let number = format!("{noise:.2}");
    let words = "usual error of a result";
    if area.height < 16 {
        line(
            buf,
            area,
            0,
            &format!("{number}  {words}"),
            ink(theme::MUTE),
        );
        return 1 + u16::from(area.height > 9);
    }
    digits::large(buf, area.x, area.y, &number, theme::INK);
    let side = column(area, digits::width(&number) as u16 + 3, area.width);
    line(buf, side, 3, words, ink(theme::MUTE));
    5
}

/// The two arrows around the chosen value, for the mouse.
fn arrows(app: &mut App, chosen: &str, rows: &[Row]) {
    let Some(at) = pages::place(app, chosen) else {
        return;
    };
    let value = rows.iter().find(|r| r.item.id == chosen);
    let value = value.and_then(|r| r.item.value.split_once('‹'));
    if let Some((_, dial)) = value {
        let end = at.width.saturating_sub(3);
        let start = end.saturating_sub(width(dial) as u16);
        app.hit(column(at, start, 3), Intent::Press(KeyCode::Left));
        app.hit(column(at, end, 3), Intent::Press(KeyCode::Right));
    }
}
