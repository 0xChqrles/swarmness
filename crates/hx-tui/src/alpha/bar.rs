//! The top of the window: the parts as tabs, and the place of the dashboard. That is the top of the
//! sidebar where there is one, and the right end of the tabs elsewhere.
//!
//! One rule for both, and for the tiles of the accounts: dashes are a place that is free, a tile is
//! a thing that is there, and light is what is alive or in front.

use std::f64::consts::TAU;

use crossterm::event::KeyCode;
use hx_bench::services::address;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use super::screens::{SIDE, WITH_SIDE};
use super::tiles::{self, frame, glow, ground, ground_of, is_flat, solid, WHITE};
use super::{App, At, Front, Tab, TABS};
use crate::fx::Depth;
use crate::kit::{bold, column, hint, ink, inset, level, line, right, row};
use crate::text::width;
use crate::theme::{self, beam, heat, mix, rgb};

/// From this height on a tab is a tile with half a line of air above and below its name. One line
/// less, and the accounts would lose their large numbers to it.
const TALL: u16 = 31;
/// The heights of the square: with the chart and air above the button, with the chart, with all its
/// words, on one line in its edge. What is lower still is that line alone.
pub(super) const SQUARE: [u16; 4] = [10, 9, 5, 3];
/// The lines of the chart, and its columns of dots.
const CHART: u16 = 3;
const COLUMNS: u16 = 16;
/// The keys that change the part, with the gap between them.
const KEYS: [(&str, &str, KeyCode); 2] = [
    ("tab", "next", KeyCode::Tab),
    ("shift+tab", "previous", KeyCode::BackTab),
];
const KEYS_WIDE: u16 = 29;

/// How the tabs stand. The first one that fits counts, whichever part is in front.
struct Look {
    /// The narrowest window for it.
    least: u16,
    left: u16,
    pad: u16,
    gap: u16,
    /// The signs stand on a ground of their own.
    has_blocks: bool,
    is_short: bool,
}

const LOOKS: [Look; 4] = [
    Look::new(120, 2, 2, 1, true, false),
    Look::new(0, 2, 1, 1, true, false),
    Look::new(0, 1, 1, 1, false, false),
    Look::new(0, 0, 1, 0, false, true),
];

impl Look {
    const fn new(
        least: u16,
        left: u16,
        pad: u16,
        gap: u16,
        has_blocks: bool,
        is_short: bool,
    ) -> Self {
        Self {
            least,
            left,
            pad,
            gap,
            has_blocks,
            is_short,
        }
    }

    fn name(&self, tab: Tab, is_front: bool) -> &'static str {
        match tab {
            _ if !self.is_short || is_front => tab.words(),
            Tab::Workers => "Work",
            Tab::Instruments => "Instr",
            Tab::Accounts => "Accts",
            Tab::Settings => "Set",
            Tab::Chat => tab.words(),
        }
    }

    fn wide(&self, name: &str, sign: Option<&str>) -> u16 {
        let sign = match sign.map(width) {
            // The same air on both sides of the block.
            Some(sign) if self.has_blocks => sign as u16 + 4 - self.pad,
            Some(sign) => sign as u16 + 1,
            None => 0,
        };
        2 * self.pad + width(name) as u16 + sign
    }
}

/// How many lines the tabs take.
fn high(area: Rect) -> u16 {
    match area.height {
        TALL.. => 3,
        20.. => 2,
        _ => 1,
    }
}

/// Where the part in front begins.
pub(super) fn end(area: Rect) -> u16 {
    match high(area) {
        3 => 4,
        high => high,
    }
}

/// The tabs, and what stands at their right. Returns whether they name the keys that change the
/// part.
pub(super) fn draw(app: &mut App, buf: &mut Buffer, area: Rect, has_side: bool) -> bool {
    let top = level(area, 0, high(area));
    // No tab moves when the owner goes to a part without a sidebar.
    let room = match area.width {
        wide @ WITH_SIDE.. => wide - SIDE,
        wide => wide,
    };
    let end = tabs(app, buf, top, room);
    let room = match has_side {
        true => room,
        false => corner(app, buf, top, end),
    };
    // A question is answered first: they do nothing then.
    if end + 4 + KEYS_WIDE + 2 > room || matches!(app.front, Front::Asking(_)) {
        return false;
    }
    let names = row(top, (top.height - 1) / 2);
    let mut x = end + 4;
    for (key, does, code) in KEYS {
        let used = hint(buf, names, x, key, does, theme::SOFT);
        app.places.push((column(names, x, used - 3), At::Key(code)));
        x += used;
    }
    true
}

/// Each part, and its sign when something goes on there. Returns the column after the last one.
fn tabs(app: &mut App, buf: &mut Buffer, top: Rect, room: u16) -> u16 {
    let front = app.tab();
    let at_work = match app.workers_at_work() {
        0 => None,
        n => Some((n.to_string(), at_work_tone(app), theme::LINK)),
    };
    let used_up = tiles::has_used_up(app);
    let used_up = used_up.then(|| ("!".to_string(), theme::OVER, theme::WARN));
    let sign_of = |tab| match tab {
        Tab::Workers => at_work.as_ref(),
        Tab::Accounts => used_up.as_ref(),
        _ => None,
    };
    let places = |look: &Look| {
        let mut x = look.left;
        TABS.map(|tab| {
            let sign = sign_of(tab).map(|(words, ..)| words.as_str());
            let wide = look.wide(look.name(tab, tab == front), sign);
            x += wide + look.gap;
            (x - wide - look.gap, wide)
        })
    };
    let end = |look: &Look| places(look).last().map_or(0, |(x, wide)| x + wide);
    let fits = |look: &&Look| top.width >= look.least && end(look) <= room;
    let look = LOOKS.iter().find(fits).unwrap_or(&LOOKS[3]);
    let is_flat = is_flat(app.depth);
    for (tab, (x, wide)) in TABS.into_iter().zip(places(look)) {
        let at = column(top, x, wide);
        let is_front = tab == front;
        let tone = match top.height {
            // Nothing else says there which one is in front.
            1 if is_front => theme::RAISED,
            _ => ground_of(app.depth, is_front),
        };
        let name = row(at, (top.height - 1) / 2);
        ground(buf, name, tone);
        if top.height == 3 && !is_flat {
            line(buf, at, 0, &"▄".repeat(at.width.into()), ink(tone));
            line(buf, at, 2, &"▀".repeat(at.width.into()), ink(tone));
        }
        if is_front && top.height > 1 {
            for x in 0..at.width {
                let tone = beam((f64::from(x) + 0.5) / f64::from(at.width));
                line(buf, column(at, x, 1), top.height - 1, "▀", ink(tone));
            }
        }
        let style = match is_front {
            true => bold(WHITE),
            false => ink(theme::SOFT),
        };
        let words = look.name(tab, is_front);
        line(buf, inset(name, look.pad), 0, words, style);
        let used = look.pad + width(words) as u16;
        if let Some((words, block, tone)) = sign_of(tab) {
            let after = column(name, used + 1, at.width);
            if look.has_blocks && !is_flat {
                button(buf, after, words, *block);
            } else {
                let after = column(after, look.has_blocks.into(), after.width);
                line(buf, after, 0, words, bold(*tone));
            }
        }
        app.places.push((at, At::Tab(tab)));
    }
    end(look)
}

/// It breathes while somebody works.
fn at_work_tone(app: &App) -> Color {
    if app.depth != Depth::True {
        return theme::AT_WORK;
    }
    let part = app.now.timestamp_millis().rem_euclid(3000) as f64 / 3000.0;
    let violet = mix(heat(0.5), theme::BG, 0.5);
    mix(theme::AT_WORK, violet, (1.0 - (part * TAU).cos()) * 0.3)
}

/// Bold words on a ground of their own. Returns the cells used.
fn button(buf: &mut Buffer, at: Rect, words: &str, tone: Color) -> u16 {
    let words = format!(" {words} ");
    let at = column(row(at, 0), 0, width(&words) as u16);
    ground(buf, at, tone);
    line(buf, at, 0, &words, bold(WHITE))
}

// ------------------------------------------------------------------------------- the dashboard

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    /// There is none, and the keeper can build it.
    Free,
    Up(u16),
    Down,
}

impl Page {
    /// `None`: there is nothing to press.
    pub(super) fn of(app: &App) -> Option<Self> {
        match app.view.port {
            Some(_) if app.view.page_trouble.is_some() => Some(Self::Down),
            Some(port) => Some(Self::Up(port)),
            None => app.can_ask_for_page().then_some(Self::Free),
        }
    }

    fn opens(self) -> At {
        match self {
            Self::Free => At::NoPage,
            Self::Up(port) => At::Page(port),
            // There stands why.
            Self::Down => At::Tab(Tab::Settings),
        }
    }

    fn name(self) -> (&'static str, Color) {
        match self {
            Self::Free => ("+ Dashboard", theme::NAME),
            Self::Up(_) => ("Dashboard", WHITE),
            Self::Down => ("Dashboard is down", theme::WARN),
        }
    }

    fn edge(self, buf: &mut Buffer, at: Rect, depth: Depth) {
        match self {
            Self::Free => frame(buf, at, theme::DASH, true),
            _ => solid(buf, at, depth, self != Self::Down),
        }
    }
}

fn short(port: u16) -> String {
    address(port).replace("http://", "")
}

/// At the right of the tabs, where there is no sidebar. Returns where it begins.
fn corner(app: &mut App, buf: &mut Buffer, top: Rect, end: u16) -> u16 {
    let Some(page) = Page::of(app) else {
        return top.width;
    };
    let is_tall = top.height == 3;
    let pad = if is_tall { 2 } else { 1 };
    let (name, tone) = page.name();
    let link = match page {
        Page::Up(port) => format!("  {}", short(port)),
        _ => String::new(),
    };
    // From the whole of it to the least that still says it.
    let forms = match page {
        Page::Free if is_tall => vec![(name, "", 4), (name, "", 0)],
        Page::Free => vec![(name, "", 1), (name, "", 0)],
        Page::Up(_) => vec![(name, link.as_str(), pad), (name, "", pad)],
        Page::Down => vec![(name, "", pad), (name, "", 0), ("Dashboard !", "", pad)],
    };
    for (name, link, pad) in forms {
        let wide = (width(name) + width(link)) as u16 + 2 * pad;
        if end + 2 + wide + 2 > top.width {
            continue;
        }
        let at = column(top, top.width - 2 - wide, wide);
        let words = inset(row(at, (top.height - 1) / 2), pad);
        if is_tall && pad > 0 {
            page.edge(buf, at, app.depth);
        } else if pad > 0 {
            let tone = match page {
                // A button, as in the square.
                Page::Free if !is_flat(app.depth) => theme::KEY,
                _ => ground_of(app.depth, page != Page::Down),
            };
            ground(buf, row(at, 0), tone);
        }
        let used = line(buf, words, 0, name, bold(tone));
        let rest = column(words, used, words.width);
        line(buf, rest, 0, link, ink(theme::LINK));
        app.places.push((at, page.opens()));
        return top.width - 2 - wide;
    }
    top.width
}

/// The top of the sidebar, as high as `at`.
pub(super) fn square(app: &mut App, buf: &mut Buffer, at: Rect, page: Page) {
    app.places.push((at, page.opens()));
    let has_edge = at.height >= SQUARE[3];
    if has_edge {
        page.edge(buf, at, app.depth);
    }
    let inside = inset(at, 3);
    let mut inside = level(inside, has_edge.into(), at.height);
    if at.height >= SQUARE[1] {
        chart(app, buf, at, inside, page);
        inside = level(inside, CHART + 1, inside.height);
    }
    let (name, tone) = page.name();
    let (words, does, short_does, key) = match page {
        Page::Free => (
            "A web page to follow this goal.".to_string(),
            "Ask the keeper for it",
            "Ask for it",
            theme::KEY,
        ),
        Page::Up(port) => (address(port), "Open in the browser", "Open", theme::ON),
        Page::Down => (
            "It cannot be opened now.".to_string(),
            "See why",
            "See why",
            theme::KEY,
        ),
    };
    let used = line(buf, inside, 0, name, bold(tone));
    let link = ink(theme::LINK).add_modifier(Modifier::UNDERLINED);
    let is_up = matches!(page, Page::Up(_));
    if at.height >= SQUARE[2] {
        line(
            buf,
            inside,
            1,
            &words,
            if is_up { link } else { ink(theme::SOFT) },
        );
        let air = u16::from(at.height >= SQUARE[0]);
        button(buf, level(inside, 2 + air, 1), does, key);
        return;
    }
    let long = width(short_does) as u16 + 2;
    let end = inside.width - long;
    button(buf, column(inside, end, long), short_does, key);
    if let Page::Up(port) = page {
        let between = column(inside, used + 1, end - used - 1);
        let room = usize::from(between.width);
        let words = short(port);
        if width(&words) <= room {
            right(buf, between, 0, &words, link);
        }
    }
}

/// A small picture of a dashboard: a rise of dots, a sketch until there is one, and then lit. It is
/// no number of the goal.
fn chart(app: &App, buf: &mut Buffer, whole: Rect, at: Rect, page: Page) {
    let is_lit = matches!(page, Page::Up(_));
    let sign = if !is_lit && is_flat(app.depth) {
        "○"
    } else {
        "●"
    };
    let mut lights = Vec::new();
    for x in 0..COLUMNS {
        let tone = match is_lit {
            true => beam((f64::from(x) + 0.5) / f64::from(COLUMNS)),
            false => theme::SKETCH,
        };
        for up in 0..=x * CHART / COLUMNS {
            let (x, y) = (2 * x, CHART - 1 - up);
            line(buf, column(at, x, 1), y, sign, ink(tone));
            lights.push(((at.x + x).into(), (at.y + y).into(), rgb(tone)));
        }
    }
    if is_lit && app.depth == Depth::True {
        glow(buf, &lights, inset(level(whole, 1, CHART + 1), 1), 0.2);
    }
}
