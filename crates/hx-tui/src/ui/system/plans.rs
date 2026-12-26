//! The subscriptions: which one can start a leg, and how much of it is used.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::{pages, Does, Page, Row};
use crate::app::App;
use crate::data::{Slot, Window};
use crate::kit::{bar, column, ink, line, right, row};
use crate::text::{plain, width};
use crate::theme;
use crate::ui::clock;

const BAR: u16 = 24;

/// Whether a plan can take a leg now, in the words used everywhere.
pub struct Standing {
    pub free: bool,
    pub words: String,
    /// Colour when only the owner can change it.
    pub tone: Option<Color>,
    /// The way out, when there is one.
    pub help: String,
}

pub fn slot<'a>(app: &'a App, id: &str) -> Option<&'a Slot> {
    app.snap.slots.iter().find(|s| s.slot.slot_id == id)
}

pub fn standing(app: &App, slot: &Slot) -> Standing {
    let s = &slot.slot;
    let held = |words: &str, tone, help: String| Standing {
        free: false,
        words: words.to_string(),
        tone,
        help,
    };
    let named = |list: &[String]| list.iter().any(|p| *p == s.slot_id || *p == s.vendor);
    let controls = app.snap.status.as_ref().map(|s| &s.controls);
    if !s.enabled {
        return held("off", None, String::new());
    }
    if s.share_pct <= 0.0 {
        return held("limited to nothing", None, String::new());
    }
    if controls.is_some_and(|c| named(&c.paused_providers)) {
        let help = format!("hx resume --provider {} lets it go on.", s.vendor);
        return held("paused", Some(theme::SIGNAL), help);
    }
    if controls.is_some_and(|c| named(&c.quarantined_providers)) {
        let help = "It starts again once hx doctor passes.".to_string();
        return held("held by a failed check", Some(theme::SIGNAL), help);
    }
    if !is_overflow_off(app, slot) {
        let help = format!(
            "Nobody confirmed that paid overflow is off. Look at the settings page of the plan, \
             then:\nhx attest {} overflow off",
            s.slot_id
        );
        return held("waits for your check", Some(theme::SIGNAL), help);
    }
    if slot.windows.is_empty() {
        return held("not read yet", None, String::new());
    }
    if let Some(t) = slot.rests_until() {
        return held(
            &format!("rests until {}", clock(app, t)),
            None,
            String::new(),
        );
    }
    // Without a fresh reading the harness starts nothing.
    if slot.windows.iter().any(|w| w.allowed.is_none()) {
        return held("not read since its reset", None, String::new());
    }
    Standing {
        free: true,
        ..held("free", None, String::new())
    }
}

/// What the owner confirmed. A named slot never inherits what was confirmed for its vendor.
fn is_overflow_off(app: &App, slot: &Slot) -> bool {
    let Some(status) = &app.snap.status else {
        return false;
    };
    let find = |name: &str| {
        // The name of a slot holds a colon, so the two parts are compared together.
        let wanted = format!("{name}:overflow");
        let mut list = status.attestations.iter();
        list.find(|a| format!("{}:{}", a.provider, a.subject) == wanted)
    };
    let default = slot.slot.is_default_slot();
    find(&slot.slot.slot_id)
        .or_else(|| find(&slot.slot.vendor).filter(|_| default))
        .is_some_and(|a| a.value.trim().eq_ignore_ascii_case("off"))
}

/// The same words as a sentence: `claude:1 rests until 02:46.`
pub fn sentence(app: &App, id: &str) -> String {
    let Some(slot) = slot(app, id) else {
        return format!("{id} is gone.");
    };
    let words = standing(app, slot).words;
    let acts = words.starts_with("rests") || words.starts_with("waits");
    format!("{id} {}{words}.", if acts { "" } else { "is " })
}

/// Plans that can take a leg now.
pub fn free(app: &App) -> usize {
    let slots = app.snap.slots.iter();
    slots.filter(|s| standing(app, s).free).count()
}

pub fn rows(app: &App) -> Vec<Row> {
    let mut rows: Vec<Row> = app
        .snap
        .slots
        .iter()
        .map(|s| {
            let id = &s.slot.slot_id;
            // The vendor's tool has another name than the family of its models.
            let title = match s.slot.vendor.as_str() {
                "agy" => format!("{id}, runs gemini"),
                "codex" => format!("{id}, runs gpt"),
                _ => id.clone(),
            };
            let now = standing(app, s);
            Row::new(id, &title, now.words, Does::Open(Page::Plan(id.clone()))).tone(now.tone)
        })
        .collect();
    let rules = match app.snap.rules.len() {
        0 => "none".to_string(),
        n => n.to_string(),
    };
    rows.push(Row::new(
        "#rules",
        "Routing rules",
        rules,
        Does::Open(Page::Rules),
    ));
    rows
}

/// How much of each plan is used, between its name and its state, where there is room for it.
pub fn bars(app: &App, buf: &mut Buffer, rows: &[Row]) {
    let plans = || rows.iter().filter(|r| slot(app, &r.item.id).is_some());
    let names = plans().map(|r| width(&r.item.title)).max().unwrap_or(0) as u16;
    let words = plans().map(|r| width(&r.item.value)).max().unwrap_or(0) as u16;
    for r in plans() {
        let window = slot(app, &r.item.id).filter(|s| s.slot.enabled);
        let window = window.and_then(Slot::tightest);
        if let (Some(w), Some(at)) = (window, pages::place(app, &r.item.id)) {
            gauge(buf, row(at, 0), names + 4, words + 3, w);
        }
    }
}

/// Every window of one plan. Returns the lines used, with the air under them.
pub fn windows(app: &App, buf: &mut Buffer, area: Rect, id: &str) -> u16 {
    let windows = slot(app, id).map_or(&[][..], |s| &s.windows);
    for (i, w) in windows.iter().enumerate() {
        let at = row(area, i as u16);
        let text = crate::kit::inset(at, 1);
        let percent = |v: f64| format!("{:.0} %", v * 100.0);
        let words = match (w.used, w.allowed) {
            (Some(used), Some(allowed)) => {
                format!("{} used, {} allowed", percent(used), percent(allowed))
            }
            (Some(used), None) => format!("{} used", percent(used)),
            _ => "not read since its reset".to_string(),
        };
        line(buf, text, 0, &window_name(&w.name), ink(theme::INK));
        right(buf, text, 0, &words, ink(theme::MUTE));
        gauge(buf, at, 11, 28, w);
    }
    windows.len() as u16 + u16::from(area.height > 9 && !windows.is_empty())
}

/// What is used, with a mark at what is allowed by now.
fn gauge(buf: &mut Buffer, at: Rect, from: u16, tail: u16, w: &Window) {
    let room = at.width.saturating_sub(from + tail);
    if let (Some(used), true) = (w.used, room >= 8) {
        bar(
            buf,
            column(at, from, room.min(BAR)),
            used,
            w.allowed,
            theme::INK,
        );
    }
}

fn window_name(name: &str) -> String {
    match name {
        "5h" | "five_hour" => "5 hours".to_string(),
        "weekly" | "week" | "seven_day" => "Week".to_string(),
        other => plain(other),
    }
}
