//! The frame around every screen, and the skeleton they all share: one sentence that answers the
//! question of the screen, then one list or one picture. What else there is stands behind Enter.

pub mod decide;
pub mod feed;
mod goal;
pub mod help;
pub mod legs;
pub mod palette;
pub mod range;
pub mod record;
pub mod strategist;
pub mod system;
pub mod welcome;

use chrono::{Local, TimeZone};
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::Frame;

use crate::app::{App, Intent, Note, Overlay, Purpose, View};
use crate::data::Slot;
use crate::fx;
use crate::kit::{
    bold, clear, column, hint, ink, inset, level, lift, line, paragraph, right, row, scrollbar,
    spans, Cursor,
};
use crate::text::{count, span, width, wrap};
use crate::theme;

/// A key and what it does here.
pub type Hint = (&'static str, &'static str);

/// Smallest screen that still shows something useful.
pub const LEAST: (u16, u16) = (40, 12);

pub fn render(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    app.clear_hits();
    for cell in &mut buf.content {
        cell.reset();
        cell.set_bg(theme::BG).set_fg(theme::INK);
    }
    if area.width < LEAST.0 || area.height < LEAST.1 {
        too_small(buf, area, app);
    } else if app.opening || app.is_unreadable() {
        no_picture(app, buf, area);
        overlays(app, buf, area);
    } else if !app.snap.initialized {
        welcome::draw(app, buf, area);
        overlays(app, buf, area);
    } else {
        header(app, buf, row(inset(area, 1), 0));
        let body = level(area, 2, area.height - 3);
        match app.view {
            View::Range => range::draw(app, buf, body),
            View::Feed => feed::draw(app, buf, body),
            View::Decide => decide::draw(app, buf, body),
            View::Strategist => strategist::draw(app, buf, body),
            View::Legs => legs::draw(app, buf, body),
            View::System => system::draw(app, buf, body),
        }
        if app.motion {
            if let Some(before) = app.before.take() {
                let progress = (app.time - app.entered) / 0.32;
                fx::dissolve(buf, &before, body, progress);
                if progress < 1.0 {
                    app.before = Some(before);
                }
            }
        }
        app.last = Some(buf.clone());
        footer(app, buf, inset(area, 1));
        overlays(app, buf, area);
    }
    fx::finish(buf, app.depth);
}

fn too_small(buf: &mut Buffer, area: Rect, app: &App) {
    let text = format!("Needs {} by {}", LEAST.0, LEAST.1);
    line(buf, area, 0, &text, ink(theme::MUTE));
    if app.is_stopped() {
        line(buf, area, 1, "■ STOPPED", bold(theme::STOP));
    }
}

/// Before the first picture, or when there never was one: says so and shows nothing that could
/// pass for an empty ledger.
fn no_picture(app: &mut App, buf: &mut Buffer, area: Rect) {
    let room = inset(area, 3);
    let from = area.height / 3;
    let path = app.home.join("ledger").display().to_string();
    let Some(why) = app.stale.clone() else {
        line(buf, room, from, "Reading the ledger", bold(theme::INK));
        line(buf, room, from + 1, &path, ink(theme::FAINT));
        return;
    };
    let title = "The ledger could not be read";
    line(buf, room, from, title, bold(theme::STOP));
    line(buf, room, from + 1, &path, ink(theme::MUTE));
    let words = level(room, 0, area.height.saturating_sub(3));
    paragraph(buf, words, from + 3, 0, &why, ink(theme::INK));
    if app.is_stopped() {
        line(buf, room, from - 1, "■ STOPPED", bold(theme::STOP));
    }
    let foot = row(inset(area, 1), area.height - 1);
    let mut x = 0;
    for (key, label) in [
        ("r", "read it again"),
        ("S", "stop everything"),
        ("q", "leave"),
    ] {
        let w = hint(buf, foot, x, key, label, theme::MUTE);
        if let (Some(code), true) = (key_code(key), w > 0) {
            app.hit(column(foot, x, w - 3), Intent::Press(code));
        }
        x += w;
    }
}

/// How the swarm is doing: a shape, one word for narrow places, a sentence, and a colour.
pub struct State {
    pub glyph: &'static str,
    pub short: &'static str,
    pub words: String,
    pub color: Color,
}

pub fn state(app: &App) -> State {
    let is = |glyph, short, words: &str, color| State {
        glyph,
        short,
        words: words.to_string(),
        color,
    };
    if app.is_stopped() {
        return is("■", "STOPPED", "STOPPED: S clears it", theme::STOP);
    }
    let Some(status) = &app.snap.status else {
        return is("○", "Unread", "The ledger could not be read", theme::STOP);
    };
    let c = &status.controls;
    let working = app.snap.working();
    let legs = count(working, "leg");
    if status.card.frozen {
        let (short, words) = if c.supervisor_running {
            ("Drifting", "Measuring drifts, nothing is accepted")
        } else {
            ("Drifting, down", "Measuring drifts, the harness is down")
        };
        return is("■", short, words, theme::STOP);
    }
    if !c.supervisor_running {
        return is("○", "Down", "The harness is not running", theme::INK);
    }
    if c.paused {
        let words = format!("Paused, {legs} still at work");
        return is("‖", "Paused", &words, theme::MUTE);
    }
    if c.draining {
        return is(
            "‖",
            "Draining",
            &format!("Draining, {legs} left"),
            theme::MUTE,
        );
    }
    if c.lease_remaining_secs.is_none_or(|s| s <= 0) {
        let words = "No lease: no new leg may start";
        return is("‖", "No lease", words, theme::SIGNAL);
    }
    if working > 0 {
        return is("●", "At work", &format!("{legs} at work"), theme::INK);
    }
    match all_rest_until(app) {
        Some(t) => {
            let words = format!("Resting for {}", span(t - app.now()));
            is("○", "Resting", &words, theme::MUTE)
        }
        None if system::ready_plans(app) == 0 => {
            is("○", "No plan", "No plan can start a leg", theme::SIGNAL)
        }
        None => is("○", "Idle", "Idle: nothing to start", theme::MUTE),
    }
}

/// A moment as the owner's clock shows it: `02:46`, with the day when it is not within a day.
pub fn clock(app: &App, t: f64) -> String {
    let near = (t - app.now()).abs() < 86_400.0;
    let at = Local.timestamp_opt(t as i64, 0).single();
    at.map_or(String::new(), |d| {
        d.format(if near { "%H:%M" } else { "%a %H:%M" })
            .to_string()
    })
}

/// The first thing that keeps every new leg from starting, in a sentence. `None` when one can.
pub fn held_up(app: &App) -> Option<String> {
    let c = &app.snap.status.as_ref()?.controls;
    if app.is_stopped() {
        return Some("Everything is stopped".to_string());
    }
    if !c.supervisor_running {
        return Some("The harness is not running".to_string());
    }
    if c.paused {
        return Some("You paused the swarm".to_string());
    }
    if c.draining {
        return Some("The swarm is draining".to_string());
    }
    if c.lease_remaining_secs.is_none_or(|s| s <= 0) {
        return Some("There is no lease, so no leg may start".to_string());
    }
    if !app.snap.slots.iter().any(|s| s.slot.enabled) {
        return Some("No plan is on, so no leg can start".to_string());
    }
    if let Some(first) = all_rest_until(app) {
        return Some(format!("Every plan rests until {}", clock(app, first)));
    }
    (system::ready_plans(app) == 0).then(|| "No plan can start a leg now".to_string())
}

/// When the first plan is back. The swarm rests only when every plan it may use does.
fn all_rest_until(app: &App) -> Option<f64> {
    let plans = app.snap.slots.iter().filter(|s| s.slot.enabled);
    let rests: Option<Vec<f64>> = plans.map(Slot::rests_until).collect();
    rests?.into_iter().reduce(f64::min)
}

/// How far the keys of a list or a text go: a line, a page, or to an end.
fn travel(code: KeyCode, page: isize) -> Option<isize> {
    Some(match code {
        KeyCode::Up | KeyCode::Char('k') => -1,
        KeyCode::Down | KeyCode::Char('j') => 1,
        KeyCode::PageUp => -page,
        KeyCode::PageDown => page,
        KeyCode::Home | KeyCode::Char('g') => isize::MIN,
        KeyCode::End | KeyCode::Char('G') => isize::MAX,
        _ => return None,
    })
}

/// The state as the header says it. When the picture is old it says that too, and a stop still
/// shows: that one is asked of the disk.
fn state_now(app: &App) -> State {
    let mut state = state(app);
    if app.stale.is_some() {
        let old = format!("last picture is {} old", span(app.now() - app.snap.read_at));
        state.words = if app.is_stopped() {
            format!("STOPPED, {old}")
        } else {
            state.short = "Old";
            old
        };
        state.color = theme::STOP;
    }
    state
}

/// The six views on the left, how the swarm is doing on the right.
fn header(app: &mut App, buf: &mut Buffer, area: Rect) {
    let mut state = state_now(app);
    if app.demo {
        state.words = format!("Demo. {}", state.words);
    }
    let waiting = app.snap.waiting();
    let badge = match waiting {
        0 => String::new(),
        n => format!("{n} "),
    };
    let label = |v: View, named: bool| {
        let n = v as usize + 1;
        if named {
            format!(" {n} {} ", v.label())
        } else {
            format!(" {n} ")
        }
    };
    let long: usize = View::ALL.iter().map(|v| width(&label(*v, true))).sum();
    // The state is always in sight, in a word at least.
    let room = area.width as usize - badge.len() - width(state.short) - 4;
    let all = long <= room;
    let own = width(&label(app.view, true)) + 15 <= room;
    let mut x = 0;
    for view in View::ALL {
        let on = view == app.view;
        let text = label(view, all || on && own);
        let at = column(area, x, width(&text) as u16);
        let style = if on {
            bold(theme::BG).bg(theme::INK)
        } else if app.hovers(at) {
            ink(theme::INK).bg(theme::LIFT)
        } else {
            ink(theme::FAINT)
        };
        line(buf, at, 0, &text, style);
        app.hit(at, Intent::Go(view));
        x += at.width;
        if view == View::Decide && waiting > 0 {
            let at = column(area, x, badge.len() as u16);
            line(buf, at, 0, &badge, bold(theme::SIGNAL));
            app.hit(at, Intent::Go(view));
            x += at.width;
        }
    }
    let at = column(area, x + 2, area.width);
    let texts = [&state.words, state.short, ""].map(|t| format!("{} {t}", state.glyph));
    let fits = texts.iter().find(|t| width(t) <= at.width as usize);
    let text = fits.map_or(state.glyph, |t| t.trim_end());
    right(buf, at, 0, text, ink(state.color));
}

/// The column that text and lists stand in, never wider than is easy to read.
pub fn page(area: Rect) -> Rect {
    let w = area.width.saturating_sub(4).min(100);
    column(area, (area.width - w) / 2, w)
}

/// The answer to the one question this screen is for, in a sentence. Returns the room under it.
pub fn headline(buf: &mut Buffer, area: Rect, text: &str) -> Rect {
    let lines = paragraph(buf, level(area, 0, 2), 0, 0, text, bold(theme::INK)) as u16;
    let air = lines.min(2) + u16::from(area.height > 12);
    level(area, air, area.height)
}

/// A line of a list. What it is on the left, the one value worth comparing on the right.
#[derive(Debug, Clone, Default)]
pub struct Item {
    pub id: String,
    pub title: String,
    /// A second line, only where the title cannot be understood without it.
    pub note: String,
    pub value: String,
    /// Colour of the value. Plain unless it is out of the ordinary.
    pub tone: Option<Color>,
}

pub enum Entry {
    Heading(String),
    Item(Item),
}

/// The list every screen uses: arrows move, Enter opens, a click selects and a second one opens.
/// The whole row is the target.
pub fn list(app: &mut App, buf: &mut Buffer, area: Rect, entries: &[Entry], cursor: &mut Cursor) {
    let items = || {
        entries.iter().filter_map(|e| match e {
            Entry::Item(i) => Some(i),
            Entry::Heading(_) => None,
        })
    };
    let ids: Vec<&str> = items().map(|i| i.id.as_str()).collect();
    cursor.follow(&ids);
    // A short plain list breathes: a line of air between its rows, where all of them have room.
    let short = entries.len() <= 9 && entries.len() * 2 <= area.height as usize;
    let is_plain = |e: &Entry| matches!(e, Entry::Item(i) if i.note.is_empty());
    let air = usize::from(short && entries.iter().all(is_plain));
    // Where every entry starts, counting the air above a heading.
    let mut tops = Vec::new();
    let mut total = 0;
    for (n, entry) in entries.iter().enumerate() {
        total += usize::from(n > 0 && matches!(entry, Entry::Heading(_)));
        tops.push(total);
        total += match entry {
            Entry::Item(i) if !i.note.is_empty() => 2,
            Entry::Item(_) => 1 + air,
            Entry::Heading(_) => 1,
        };
    }
    let chosen = cursor.id().map(str::to_string);
    let is_chosen = |e: &Entry| matches!(e, Entry::Item(i) if Some(&i.id) == chosen.as_ref());
    let room = area.height as usize;
    if let Some(n) = entries.iter().position(is_chosen) {
        let end = tops.get(n + 1).copied().unwrap_or(total);
        // The first row brings its heading into sight with it.
        let from = if cursor.index() == 0 { 0 } else { tops[n] };
        cursor.top = cursor.top.max(end.saturating_sub(room)).min(from);
    }
    cursor.top = cursor.top.min(total.saturating_sub(room));
    for (entry, top) in entries.iter().zip(&tops) {
        let Some(y) = top.checked_sub(cursor.top).filter(|y| *y < room) else {
            continue;
        };
        let at = level(area, y as u16, 2);
        match entry {
            Entry::Heading(text) => {
                line(buf, at, 0, text, ink(theme::FAINT));
            }
            Entry::Item(item) => {
                let at = level(at, 0, if item.note.is_empty() { 1 } else { 2 });
                let on = is_chosen(entry);
                if on {
                    lift(buf, at);
                } else if app.hovers(at) {
                    lift(buf, row(at, 0));
                }
                let text = inset(at, 1);
                let tone = item.tone.unwrap_or(theme::MUTE);
                let used = right(buf, text, 0, &item.value, ink(tone));
                let left = column(text, 0, text.width.saturating_sub(used + 2));
                let style = if on {
                    bold(theme::INK)
                } else {
                    ink(theme::INK)
                };
                line(buf, left, 0, &item.title, style);
                if item.title.starts_with('✦') && left.width > 0 {
                    buf[(left.x, left.y)].set_fg(theme::SURPRISE);
                }
                line(buf, text, 1, &item.note, ink(theme::FAINT));
                app.hit(at, Intent::Select(item.id.clone()));
            }
        }
    }
    scrollbar(buf, area, cursor.top, total);
}

fn hints(app: &App) -> Vec<Hint> {
    match app.view {
        View::Range => range::hints(app),
        View::Feed => feed::hints(app),
        View::Decide => decide::hints(app),
        View::Strategist => strategist::hints(app),
        View::Legs => legs::hints(app),
        View::System => system::hints(app),
    }
}

/// The bottom line: what Enter is about to do, what just happened, or what the keys do. It grows
/// upward rather than cut what Enter will do.
fn footer(app: &mut App, buf: &mut Buffer, screen: Rect) {
    let area = row(screen, screen.height - 1);
    if let Some(armed) = app.armed.clone() {
        return ready(app, buf, screen, &armed.act.consequence());
    }
    // A message that came while something is being recorded is worth more than the wait.
    if let Some(note) = &app.note {
        let mut room = area;
        if width(&note.text) + 2 > area.width as usize {
            let more = "! all of it";
            let w = right(buf, area, 0, more, ink(theme::FAINT));
            room.width -= w + 2;
        }
        return say(buf, room, note);
    }
    if let Some((act, since)) = &app.busy {
        let dots = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let glyph = dots[(app.time * 10.0) as usize % dots.len()];
        let waited = app.time - since;
        let status = app.snap.status.as_ref();
        let asked = status.is_some_and(|s| s.controls.supervisor_running);
        let words = match act.progress() {
            words if waited <= 2.0 => words.to_string(),
            "Recording" if asked => format!("Waiting for the harness, {}", span(waited)),
            words => format!("{words}, {}", span(waited)),
        };
        spans(
            buf,
            area,
            0,
            &[
                (glyph, ink(theme::INK)),
                (" ", ink(theme::INK)),
                (&words, ink(theme::MUTE)),
            ],
        );
        return;
    }
    let mut x = 0;
    let list: Vec<Hint> = match &app.composer {
        Some((Purpose::Find, _)) => vec![("⏎", "keep"), ("esc", "close")],
        Some((purpose, _)) => {
            let does = match purpose {
                Purpose::Reject { proposal } => format!("decline {proposal}"),
                Purpose::Reopen { target } => format!("reopen {target}"),
                _ => "send".to_string(),
            };
            x = hint(buf, area, 0, "⏎", &does, theme::SIGNAL);
            app.hit(
                column(area, 0, x.saturating_sub(3)),
                Intent::Press(KeyCode::Enter),
            );
            vec![("alt ⏎", "new line"), ("esc", "keep as a draft")]
        }
        None => hints(app),
    };
    let mut end = area.width;
    if app.composer.is_none() {
        // Help keeps its place at any width. A view names three keys at most, help has the rest.
        let mut kept = vec![("?", "all keys", '?')];
        if app.demo {
            kept.push(("t", "next in the demo", 't'));
        }
        for (key, label, code) in kept {
            let w = (width(key) + 1 + width(label)) as u16;
            if end > w + 14 {
                end -= w;
                let at = column(area, end, w);
                hint(buf, at, 0, key, label, theme::MUTE);
                app.hit(at, Intent::Press(KeyCode::Char(code)));
                end -= 3;
            }
        }
    }
    let room = column(area, 0, end);
    for (key, label) in list {
        let w = hint(buf, room, x, key, label, theme::MUTE);
        if w == 0 {
            break;
        }
        if let Some(code) = key_code(key) {
            app.hit(column(area, x, w - 3), Intent::Press(code));
        }
        x += w;
    }
}

/// What just happened, on one line.
fn say(buf: &mut Buffer, area: Rect, note: &Note) {
    let (glyph, color) = note.tone.mark();
    let words = [
        (glyph, bold(color)),
        (" ", ink(color)),
        (&*note.text, ink(theme::INK)),
    ];
    spans(buf, area, 0, &words);
}

/// What Enter will do, whole at any width, and the way out of it.
fn ready(app: &mut App, buf: &mut Buffer, screen: Rect, words: &str) {
    let (enter, out) = (2, "esc cancel");
    let lines = wrap(words, screen.width.saturating_sub(enter) as usize);
    let used = width(words) as u16 + enter + 3;
    let alone = lines.len() == 1 && used + width(out) as u16 <= screen.width;
    let high = lines.len() as u16 + u16::from(!alone);
    let at = level(screen, screen.height - high, high);
    if high > 1 {
        clear(buf, at, theme::BG);
    }
    line(buf, at, 0, "⏎", bold(theme::SIGNAL));
    for (i, l) in lines.iter().enumerate() {
        line(
            buf,
            column(at, enter, at.width),
            i as u16,
            l,
            ink(theme::INK),
        );
    }
    let what = if alone {
        column(at, 0, used - 3)
    } else {
        level(at, 0, high - 1)
    };
    app.hit(what, Intent::Press(KeyCode::Enter));
    let way = column(row(at, high - 1), if alone { used } else { enter }, 10);
    hint(buf, way, 0, "esc", "cancel", theme::MUTE);
    app.hit(way, Intent::Press(KeyCode::Esc));
}

/// The key behind a hint, when it is a single one.
fn key_code(key: &str) -> Option<KeyCode> {
    let mut chars = key.chars();
    match (key, chars.next(), chars.next()) {
        ("⏎", ..) => Some(KeyCode::Enter),
        ("esc", ..) => Some(KeyCode::Esc),
        ("space", ..) => Some(KeyCode::Char(' ')),
        (_, Some(c), None) if c.is_ascii() => Some(KeyCode::Char(c)),
        _ => None,
    }
}

fn overlays(app: &mut App, buf: &mut Buffer, area: Rect) {
    let Some(top) = app.overlays.last().cloned() else {
        return;
    };
    fx::dim(buf, 0.72);
    app.clear_hits();
    match top {
        Overlay::Help(_) => help::draw(app, buf, area),
        Overlay::Log(_) => help::draw_log(app, buf, area),
        Overlay::Stop { clear, .. } => help::draw_stop(app, buf, area, clear),
        Overlay::Palette(state) => palette::draw(app, buf, area, &state),
        Overlay::Record(state) => record::draw(app, buf, area, &state),
    }
}

/// Room for an overlay of at most `w` by `h`, in the middle and a little high. Clicks inside it
/// go nowhere unless something in it says so; clicks outside close it.
pub fn sheet(app: &mut App, buf: &mut Buffer, area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    let at = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) * 2 / 5,
        width: w,
        height: h,
    };
    clear(buf, at, theme::BG);
    app.hit(at, Intent::Nothing);
    at
}

/// A click on a row of the current view.
pub fn select(app: &mut App, id: &str) {
    match app.view {
        View::Range => range::select(app, id),
        View::Feed => feed::select(app, id),
        View::Decide => decide::select(app, id),
        View::Strategist => strategist::select(app, id),
        View::Legs => legs::select(app, id),
        View::System => system::select(app, id),
    }
}

/// Id of the record in front of the owner, for `y`.
pub fn focused_id(app: &App) -> Option<String> {
    match app.view {
        View::Range => range::focused(app),
        View::Feed => feed::focused(app),
        View::Decide => decide::focused(app),
        View::Strategist => strategist::focused(app),
        View::Legs => legs::focused(app),
        View::System => system::focused(app),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_keeps_the_chosen_row_in_sight_and_its_heading_with_the_first() {
        let mut app = App::inline(std::env::temp_dir().join("no-such-home"), false);
        let mut entries = Vec::new();
        for day in ["Today", "Yesterday"] {
            entries.push(Entry::Heading(day.to_string()));
            entries.extend((0..9).map(|i| {
                Entry::Item(Item {
                    id: format!("{day}{i}"),
                    title: format!("Result {i} of {day}"),
                    note: if i % 2 == 0 {
                        "why".into()
                    } else {
                        String::new()
                    },
                    value: "+0.31".to_string(),
                    ..Item::default()
                })
            }));
        }
        for height in [1, 2, 5, 30] {
            for w in [4, 30, 90] {
                let area = Rect::new(0, 0, w, height);
                let mut cursor = Cursor::default();
                for i in 0..18 {
                    let mut buf = Buffer::empty(Rect::new(0, 0, w + 1, height));
                    app.clear_hits();
                    list(&mut app, &mut buf, area, &entries, &mut cursor);
                    let id = cursor.id().unwrap().to_string();
                    let seen = app
                        .hits()
                        .iter()
                        .any(|(_, h)| *h == Intent::Select(id.clone()));
                    assert!(seen || height == 1, "{id} {i} at {w}x{height}");
                    if i == 0 && height > 1 && w > 9 {
                        let first: String = (0..5).map(|x| buf[(x, 0)].symbol()).collect();
                        assert_eq!(first, "Today");
                    }
                    let ids: Vec<&str> = entries
                        .iter()
                        .filter_map(|e| match e {
                            Entry::Item(i) => Some(i.id.as_str()),
                            Entry::Heading(_) => None,
                        })
                        .collect();
                    cursor.step(&ids, 1);
                }
            }
        }
    }
}
