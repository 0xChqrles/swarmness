//! The page of the accounts: a tile for each one, with how much of it is left, and a free tile to add
//! another. Also the same limits as the lines beside the talk.

use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::KeyCode;
use hx_adapters::accounts::{
    percent_left, shown, Account, Window, FIVE_HOURS, LIMIT_REACHED, NO_NUMBER, PLAN_ENDS, VENDORS,
    WEEK,
};
use hx_adapters::types::OF_MODEL;
use hx_bench::ask::clock;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::chat::lasted;
use super::screens::{draw_lines, flow, name_of, until_when, who_with};
use super::{App, Asks, At, Front, Question, Tab, ADD, NAME_WIDE};
use crate::fx::{self, Depth};
use crate::kit::{bold, clear, column, ink, inset, level, line, right, scrollbar, spans};
use crate::text::{clean, count, cut, width, wrap};
use crate::theme::{self, heat, heat_ink, mix, rgb};

pub(super) const WHITE: Color = Color::Rgb(255, 255, 255);
/// The cells of the switch, and of an answer or a vendor that is chosen.
const SWITCH: u16 = 7;
const CHOSEN: Color = Color::Rgb(236, 236, 242);
const ON_CHOSEN: Color = Color::Rgb(12, 12, 14);
/// The fewest lines from one tile to the next.
const LEAST: u16 = 6;
/// What to know before hx uses an account.
const NOTE: &str = "Agents have full access to this computer.";
const HERE: &str = "signed in without hx";
/// The sign of something to add.
const PLUS: [&str; 5] = [
    "    ██    ",
    "    ██    ",
    "██████████",
    "    ██    ",
    "    ██    ",
];
/// With so many percent left a week is nearly used up (PROPOSED).
const NEAR: u32 = 15;
/// The bars: of the 5 hours on the page and beside the talk, and of a week. The last two tell what is
/// left from what is gone where there are no colours.
const FULL: &str = "█";
const HALF: &str = "▄";
const THICK: &str = "━";
const THIN: &str = "─";
const NO_LIMIT: &str = "no limit";
/// The large sign for that, as high as the numbers.
const ENDLESS: [&str; 3] = [" ▄▄▄   ▄▄▄ ", "█   ▀▄▀   █", "▀▄▄▄▀ ▀▄▄▄▀"];
const STAYS: &str = "Can be turned off, not removed.";

// ------------------------------------------------------------------------------- what is known

/// The limits of an account.
pub(super) enum Limits {
    /// The 5 hours and the week.
    Both([Option<Limit>; 2]),
    /// The plan has no 5 hours.
    Week(Option<Limit>),
    /// It is not known of which limit that is.
    One(Limit),
}

pub(super) struct Limit {
    /// As it is on record. Whatever is shown is what is left.
    used: f64,
    /// When it starts again, and how long that is from now.
    again: Option<(String, String)>,
    /// The same where there is little room: the time within a day from now, and else the day.
    short: String,
}

impl Limit {
    fn new(window: &Window, now: DateTime<Utc>) -> Self {
        let again = window.resets_at.map(|at| {
            let left = at - now;
            let left = match left.num_minutes() {
                minutes @ ..60 => format!("{}m", minutes.max(1)),
                ..600 => lasted(left),
                minutes @ ..2880 => format!("{}h", minutes / 60),
                minutes => count((minutes as usize + 720) / 1440, "day"),
            };
            (clock(at, now), left)
        });
        let is_soon = |at: DateTime<Utc>| at - now < TimeDelta::days(1);
        let is_soon = window.resets_at.is_some_and(is_soon);
        let time = again.as_ref().map_or("", |(time, _)| time);
        let short = match time.rsplit_once(' ') {
            Some((_, time)) if is_soon => time,
            Some((day, _)) => day,
            None => time,
        };
        Self {
            used: window.used,
            short: short.to_string(),
            again,
        }
    }

    /// The colour of its number.
    fn tone(&self, is_on: bool) -> Color {
        match is_on {
            true => heat_ink(self.used),
            false => theme::GREY,
        }
    }

    fn left(&self) -> u32 {
        percent_left(self.used)
    }

    fn is_used_up(&self) -> bool {
        self.left() == 0
    }

    /// Nothing where nothing is used: then there is nothing to wait for. The week says its day, but
    /// within a day how long that is: a time alone could be one that is over.
    fn resets(&self, is_week: bool) -> String {
        match &self.again {
            _ if self.used <= 0.0 => String::new(),
            Some(_) if is_week && !self.short.contains(':') => format!("resets {}", self.short),
            Some((_, left)) => format!("resets in {left}"),
            None => String::new(),
        }
    }

    fn used_up(&self) -> String {
        match self.short.as_str() {
            "" => "Used up".to_string(),
            until => format!("Used up until {until}"),
        }
    }
}

/// `39 % left`
fn written(used: f64) -> String {
    format!("{} % left", percent_left(used))
}

fn limits_of(app: &App, a: &Account) -> Limits {
    let known = a.limits.known(app.now);
    let of = |name: &str| {
        let (_, window) = known.iter().find(|(n, _)| *n == name)?;
        Some(Limit::new(window, app.now))
    };
    match ([FIVE_HOURS, WEEK].map(of), of("")) {
        ([None, None], Some(limit)) => Limits::One(limit),
        ([None, week], _) if a.limits.no_five_hours => Limits::Week(week),
        (both, _) => Limits::Both(both),
    }
}

/// Why hx cannot use an account whatever its limits, and what helps.
fn trouble_of(app: &App, a: &Account) -> Option<(&'static str, String)> {
    if app.removing.contains_key(&a.id) {
        let words = "What runs on it ends first.";
        return Some(("Being removed", words.to_string()));
    }
    if a.removal.is_some() {
        return Some(("Not removed yet", "x tries again.".to_string()));
    }
    (!a.signed_in).then(|| ("Signed out", "Sign in to use it.".to_string()))
}

/// How far hx uses such an account, whole and in few words.
fn how_far(app: &App, a: &Account) -> Option<[String; 2]> {
    let left = percent_left(PLAN_ENDS);
    if !a.limits.is_paid || trouble_of(app, a).is_some() {
        return None;
    }
    let Some(closed) = a.outside_plan(app.now) else {
        let whole = format!("Paid usage is on. I stop at {left} % left.");
        return Some([whole, format!("Stops at {left} % left")]);
    };
    let until = clock(closed.until, app.now);
    Some(match closed.why.as_str() {
        NO_NUMBER if closed.until <= app.now => [
            "Paid usage is on and what is left is unknown. I ask before I use it.".to_string(),
            "Asks first".to_string(),
        ],
        NO_NUMBER => [
            format!("Paid usage is on and what is left is unknown. I ask at {until}."),
            format!("Waits until {until}"),
        ],
        _ => [
            format!("Stopped{}", until_when(a, &until, app.now)),
            format!("Stopped until {until}"),
        ],
    })
}

fn is_being_asked(app: &App, a: &Account) -> bool {
    let asked = app.asked.get(&a.id);
    asked.is_some_and(|asked| asked.done_at.is_none())
}

/// Whose it is, in at most so many cells.
fn whose(app: &App, a: &Account, room: usize) -> String {
    let address = app.asked.get(&a.id).and_then(|asked| asked.address.clone());
    match address {
        None if !a.signed_in => String::new(),
        None if a.already_here => cut(HERE, room),
        None if is_being_asked(app, a) => String::new(),
        None => "signed in".to_string(),
        Some(address) => {
            let both = format!("{address}, {HERE}");
            match a.already_here && width(&both) <= room {
                true => both,
                false => cut(&address, room),
            }
        }
    }
}

/// `1 worker at work`. On an account that is off nothing begins any more.
fn who_is_on(app: &App, a: &Account) -> Option<String> {
    let who = who_with(&app.view, &a.id)?;
    let does = if a.selected { "at work" } else { "finishing" };
    Some(format!("{who} {does}"))
}

fn is_leaving(app: &App, a: &Account) -> bool {
    a.removal.is_some() || app.removing.contains_key(&a.id)
}

/// All that is known about an account and has no place in its tile.
fn also(app: &App, a: &Account, form: &Form, room: u16) -> Vec<(String, Style)> {
    let now = app.now;
    let quiet = ink(theme::QUIET);
    let mut says = Vec::new();
    says.extend(how_far(app, a).map(|[whole, _]| (whole, quiet)));
    // What the tile says in red.
    let is_in_tile = |until: &str| {
        let known = a.limits.known(now);
        known.iter().any(|(name, window)| {
            let limit = Limit::new(window, now);
            let time = limit.again.as_ref().map(|(time, _)| time.as_str());
            [FIVE_HOURS, WEEK].contains(name) && limit.is_used_up() && time == Some(until)
        })
    };
    for (model, closed) in &a.limits.closed {
        if closed.until <= now || !a.signed_in {
            continue;
        }
        let model = model.trim_start_matches(OF_MODEL);
        let of: Vec<&str> = model.split('@').filter(|w| !w.is_empty()).collect();
        let with = match of[..] {
            [] => String::new(),
            _ => format!(" with {}", clean(&of.join(", "))),
        };
        let until = clock(closed.until, now);
        let words = match closed.why.as_str() {
            LIMIT_REACHED if of.is_empty() && is_in_tile(&until) => continue,
            LIMIT_REACHED => format!("Used up{with} until {until}."),
            why => format!("Not used{with} until {until}: {}.", clean(why)),
        };
        says.push((words, ink(theme::WARN)));
    }
    for (name, window) in a.limits.known(now) {
        let limit = Limit::new(&window, now);
        let resets = limit
            .again
            .as_ref()
            .map(|(_, left)| format!("resets in {left}"));
        let resets = resets.filter(|_| limit.used > 0.0);
        let is_week = name == WEEK;
        let words = match name {
            // Those of a single model have no place in the tile.
            FIVE_HOURS | WEEK | "" => match resets {
                Some(resets) if !form.has_times && trouble_of(app, a).is_none() => {
                    let name = if is_week { "Week" } else { "5 hours" };
                    format!("{name} {resets}.")
                }
                _ => continue,
            },
            _ => {
                let resets = resets
                    .map(|resets| format!(", {resets}"))
                    .unwrap_or_default();
                let name = clean(name).replace('_', " ");
                format!("{name}: {}{resets}.", written(limit.used))
            }
        };
        says.push((words, quiet));
    }
    if matches!(limits_of(app, a), Limits::One(_)) && !form.has_times {
        says.push(("It is not known which limit that is.".to_string(), quiet));
    }
    let whole = whose(app, a, usize::MAX);
    if !whole.is_empty() && !(form.has_times && whose(app, a, room.into()) == whole) {
        says.push((format!("{whole}."), quiet));
    }
    if let Some(who) = who_is_on(app, a).filter(|_| !form.has_times) {
        says.push((format!("{who}."), quiet));
    }
    if a.already_here && (form.foot == 0 || usize::from(room) < width(STAYS)) {
        says.push((STAYS.to_string(), quiet));
    }
    if !a.selected && !is_leaving(app, a) {
        says.push((NOTE.to_string(), quiet));
    }
    if !says.is_empty() {
        let name = format!("{}:", name_of(a));
        says.insert(0, (name, ink(theme::SOFT)));
    }
    says
}

// ------------------------------------------------------------------------------------- signs

/// Three pixels in each of five rows, the left one first.
const GLYPHS: [(char, [u8; 5]); 15] = [
    ('0', [7, 5, 5, 5, 7]),
    ('1', [2, 6, 2, 2, 7]),
    ('2', [7, 1, 7, 4, 7]),
    ('3', [7, 1, 7, 1, 7]),
    ('4', [5, 5, 7, 1, 1]),
    ('5', [7, 4, 7, 1, 7]),
    ('6', [7, 4, 7, 5, 7]),
    ('7', [7, 1, 1, 1, 1]),
    ('8', [7, 5, 7, 5, 7]),
    ('9', [7, 5, 7, 1, 7]),
    ('%', [5, 1, 2, 4, 5]),
    ('L', [4, 4, 4, 4, 7]),
    ('E', [7, 4, 6, 4, 7]),
    ('F', [7, 4, 6, 4, 4]),
    ('T', [7, 2, 2, 2, 2]),
];

/// The words in large signs, three lines high. The half line that is free is above them.
fn large(words: &str) -> [String; 3] {
    let mut rows: [String; 3] = Default::default();
    for (i, c) in words.chars().enumerate() {
        let of = GLYPHS.iter().find(|(sign, _)| *sign == c);
        let of = of.map_or([0; 5], |(_, rows)| *rows);
        let half = [0, of[0], of[1], of[2], of[3], of[4]];
        for (row, two) in rows.iter_mut().zip(half.chunks(2)) {
            row.push_str(if i > 0 { " " } else { "" });
            for bit in [4, 2, 1] {
                row.push(match (two[0] & bit > 0, two[1] & bit > 0) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    _ => ' ',
                });
            }
        }
    }
    rows
}

/// The bar of a limit is its credits: it is full when nothing is used, and gets shorter from the
/// right.
struct Meter {
    used: f64,
    is_on: bool,
    /// The sign of what is left, and of what is gone.
    signs: (&'static str, &'static str),
    wide: u16,
}

impl Meter {
    fn new(limit: &Limit, is_on: bool, sign: &'static str, wide: u16, depth: Depth) -> Self {
        Self {
            used: limit.used,
            is_on,
            // One sign in two colours, or two signs.
            signs: match is_flat(depth) {
                true => (THICK, THIN),
                false => (sign, sign),
            },
            wide,
        }
    }

    /// The cells of what is left. A little used is one that is gone, and a little left is one.
    fn left(&self) -> u16 {
        match self.used {
            used if used <= 0.0 => self.wide,
            used if used >= 1.0 => 0,
            used => {
                let left = ((1.0 - used) * f64::from(self.wide)).round() as u16;
                left.clamp(1, self.wide - 1)
            }
        }
    }

    /// All of what is left has the colour of how much that is, never that of its place: a full bar is
    /// blue to its end. It is a little bluer at the left, the more so the longer it is.
    fn tone(&self, x: u16) -> Color {
        let used = self.used.min(1.0);
        let from = (used - 0.6 * (1.0 - used)).max(0.0);
        let to = used.max(0.16);
        let place = (f64::from(x) + 0.5) / f64::from(self.left().max(1));
        let tone = heat(from + (to - from) * place);
        if self.is_on {
            return tone;
        }
        let (r, g, b) = rgb(tone);
        let grey = (f64::from(u16::from(r) + u16::from(g) + u16::from(b)) / 6.0 + 34.0) as u8;
        Color::Rgb(grey, grey, grey + 6)
    }

    fn cells(&self) -> Vec<Span<'static>> {
        let left = self.left();
        let cell = |x| match x < left {
            true => Span::styled(self.signs.0, ink(self.tone(x))),
            false => Span::styled(self.signs.1, ink(theme::UNLIT)),
        };
        (0..self.wide).map(cell).collect()
    }
}

fn cells(area: Rect) -> impl Iterator<Item = (u16, u16)> {
    (area.y..area.bottom()).flat_map(move |y| (area.x..area.right()).map(move |x| (x, y)))
}

/// The ground of a limit that is used up, at cell `x` of `wide`.
fn red(x: u16, wide: u16, is_on: bool) -> Color {
    match is_on {
        true => {
            let place = 0.8 + 0.2 * f64::from(x) / f64::from(wide);
            mix(heat(place), theme::BG, 0.2)
        }
        false => theme::KEY,
    }
}

/// Whether a ground is shown by turning a cell around, and never by its colour.
pub(super) fn is_flat(depth: Depth) -> bool {
    matches!(depth, Depth::Basic | Depth::None)
}

/// The ground of a tile. Without many colours it has none.
pub(super) fn ground_of(depth: Depth, is_raised: bool) -> Color {
    match (depth, is_raised) {
        (Depth::Basic | Depth::None, _) => theme::BG,
        (_, true) => theme::RAISED,
        // The nearest one that fewer colours have.
        (Depth::Indexed, _) => theme::LIFT,
        _ => theme::TILE,
    }
}

/// Gives cells another ground, and leaves what is written there.
pub(super) fn ground(buf: &mut Buffer, area: Rect, tone: Color) {
    for at in cells(area.intersection(buf.area)) {
        buf[at].set_bg(tone);
    }
}

fn put(buf: &mut Buffer, (x, y): (u16, u16), wide: u16, words: &str, style: Style) -> u16 {
    line(buf, Rect::new(x, y, wide, 1), 0, words, style)
}

/// A key that can be pressed, and what it does. Returns its place.
fn key(buf: &mut Buffer, (x, y): (u16, u16), (key, does): (&str, &str), app: &App) -> Rect {
    let wide = width(key) as u16;
    let end = x + wide + 2;
    if !is_flat(app.depth) {
        ground(buf, Rect::new(x, y, wide + 2, 1), theme::KEY);
    }
    put(buf, (x + 1, y), wide, key, bold(theme::INK));
    let more = width(does) as u16;
    if more > 0 {
        put(buf, (end + 1, y), more, does, ink(theme::SOFT));
    }
    Rect::new(x, y, wide + 2 + more + u16::from(more > 0), 1)
}

// ------------------------------------------------------------------------------------- the tile

/// What a tile holds, as rows from its top.
struct Form {
    /// The first limit is written large.
    is_large: bool,
    /// Whose it is, who works with it, and when its limits start again.
    has_times: bool,
    name: u16,
    label: u16,
    bar: u16,
    /// The lines of the bar.
    rows: u16,
    week: u16,
    /// Where it says how to remove it. 0: nowhere.
    foot: u16,
    high: u16,
    pad: u16,
}

impl Form {
    fn new(wide: u16, high: u16) -> Self {
        if wide < 34 || high < 13 {
            let gap = u16::from(high >= 11);
            let has_times = high >= 10;
            return Self {
                is_large: false,
                has_times,
                name: 0,
                label: if has_times { 3 } else { 1 },
                bar: if has_times { 4 } else { 2 },
                rows: 1,
                week: if has_times { 6 + gap } else { 3 },
                foot: 0,
                high: if has_times { 9 + gap } else { 5 },
                pad: 1,
            };
        }
        // Eleven rows are needed, and one of air under it. What is left over is given out in this
        // order.
        let mut free = high - 12;
        let [week_gap, top, row, bar_gap, end, name_gap, foot] =
            [1, 1, 1, 1, 1, 1, 2].map(|most| {
                let taken = if free >= most { most } else { 0 };
                free -= taken;
                taken
            });
        let label = top + 3 + name_gap;
        let bar = label + 4 + bar_gap;
        let week = bar + 2 + row + week_gap;
        Self {
            is_large: true,
            has_times: true,
            name: top,
            label,
            bar,
            rows: 2 + row,
            week,
            foot: if foot > 0 { week + 3 } else { 0 },
            high: week + 2 + foot + end,
            pad: if wide >= 46 { 3 } else { 2 },
        }
    }

    /// What a tile covers of its place, and what stands inside.
    fn areas(&self, place: Rect) -> (Rect, Rect) {
        let gap = if place.width >= 46 { 2 } else { 1 };
        let whole = Rect {
            width: place.width - gap,
            height: self.high.min(place.height),
            ..place
        };
        (whole, inset(whole, self.pad))
    }
}

/// Where the tiles stand.
struct Layout {
    across: usize,
    /// The first row in sight, how many are, and how many there are.
    first: usize,
    seen: usize,
    rows: usize,
    place: Rect,
}

impl Layout {
    /// For `all` tiles, with the one that is chosen in sight.
    fn new(area: Rect, all: usize, chosen: usize, first: usize) -> Self {
        let across = match area.width {
            76.. => 3,
            50.. => 2,
            _ => 1,
        };
        let rows = all.div_ceil(across);
        let room = area.height - 4;
        let seen = rows.min(usize::from(room / LEAST)).max(1);
        // A tile has a use for 20 lines or for 18, and what is over is air above all of them.
        let high = match room / seen as u16 {
            20.. if room > 20 * seen as u16 => 20,
            18.. => 18,
            high => high,
        };
        let has_air = room > seen as u16 * high;
        let row = chosen / across;
        Self {
            across,
            first: first
                .min(row)
                .max((row + 1).saturating_sub(seen))
                .min(rows - seen),
            seen,
            rows,
            place: Rect {
                x: area.x + 2,
                y: area.y + if has_air { 3 } else { 2 },
                width: ((area.width - 4) / across as u16).min(54),
                height: high,
            },
        }
    }

    fn at(&self, tile: usize) -> Option<Rect> {
        let row = (tile / self.across).checked_sub(self.first)?;
        (row < self.seen).then(|| Rect {
            x: self.place.x + (tile % self.across) as u16 * self.place.width,
            y: self.place.y + row as u16 * self.place.height,
            ..self.place
        })
    }
}

/// One tile, and where the mouse can press in it.
struct Tile<'a> {
    app: &'a App,
    buf: &'a mut Buffer,
    form: &'a Form,
    whole: Rect,
    inside: Rect,
    is_chosen: bool,
    /// What is typed as its name. No other key does anything then.
    typed: Option<String>,
    presses: Vec<(Rect, At)>,
}

impl Tile<'_> {
    /// Row `y` of what stands inside.
    fn row(&self, y: u16) -> Rect {
        level(self.inside, y, 1)
    }

    fn left(&mut self, y: u16, words: &str, style: Style) {
        let at = self.row(y);
        line(self.buf, at, 0, words, style);
    }

    fn right(&mut self, y: u16, words: &str, style: Style) {
        let at = self.row(y);
        right(self.buf, at, 0, words, style);
    }

    /// Returns how wide it is.
    fn key(&mut self, at: (u16, u16), code: KeyCode, words: (&str, &str)) -> u16 {
        let place = key(self.buf, at, words, self.app);
        self.presses.push((place, At::Key(code)));
        place.width
    }

    /// An account that hx may use is lit, and any other one is grey.
    fn account(&mut self, a: &Account) {
        self.head(a);
        let form = self.form;
        let trouble = trouble_of(self.app, a);
        let has_keys = self.is_chosen && self.typed.is_none();
        if has_keys && form.foot > 0 {
            let at = self.row(form.foot);
            let after = if a.already_here {
                self.left(form.foot, STAYS, ink(theme::SOFT));
                width(STAYS) as u16
            } else {
                self.key((at.x, at.y), KeyCode::Char('x'), ("x", "remove"))
            };
            // The line under the tiles names it anyway.
            if !is_leaving(self.app, a) && after + 3 + 10 <= at.width {
                let at = (at.x + after + 3, at.y);
                self.key(at, KeyCode::Char('r'), ("r", "rename"));
            }
        }
        if let Some((title, helps)) = trouble {
            self.left(form.label, title, bold(theme::WARN));
            if has_keys && !a.signed_in && !is_leaving(self.app, a) {
                let at = self.row(form.label + if form.has_times { 2 } else { 1 });
                self.key((at.x, at.y), KeyCode::Enter, ("enter", "sign in"));
                return;
            }
            let lines = wrap(&helps, self.inside.width.min(36).into());
            for (y, words) in (form.label + 1..form.high).zip(lines) {
                self.left(y, &words, ink(theme::SOFT));
            }
            return;
        }
        let asks = match is_being_asked(self.app, a) {
            true => "checking…",
            false => "not known yet",
        };
        match limits_of(self.app, a) {
            Limits::One(limit) => {
                let name = match form.is_large && self.inside.width >= 32 {
                    true => "5 hours or week",
                    false => "5h or week",
                };
                self.first(name, Some(&limit), a.selected, "not known which");
            }
            Limits::Week(week) => {
                let is_over = week.as_ref().is_some_and(Limit::is_used_up);
                self.no_limit("5 hours", a.selected && !is_over);
                self.week(week.as_ref(), a.selected, asks);
            }
            Limits::Both([five, week]) => {
                // While the week is used up the 5 hours do not count.
                let is_over = week.as_ref().is_some_and(Limit::is_used_up);
                self.first("5 hours", five.as_ref(), a.selected && !is_over, asks);
                self.week(week.as_ref(), a.selected, asks);
            }
        }
    }

    /// The name, the switch, whose it is and who works with it.
    fn head(&mut self, a: &Account) {
        let tone = match (self.is_chosen, a.selected) {
            (true, _) => theme::INK,
            (_, true) => theme::NAME,
            _ => theme::GREY,
        };
        match self.typed.clone() {
            Some(typed) => self.field(a, &typed),
            None => self.name(a, tone),
        }
        if self.form.has_times {
            self.whose(a);
        }
    }

    /// The vendor, and what is typed behind it.
    fn field(&mut self, a: &Account, typed: &str) {
        let at = self.row(self.form.name);
        let wide = NAME_WIDE as u16 + 1;
        let vendor = cut(shown(a.vendor), (at.width - wide - 1).into());
        let after = line(self.buf, at, 0, &vendor, bold(theme::INK)) + 1;
        let field = column(at, after, wide);
        if !is_flat(self.app.depth) {
            ground(self.buf, field, theme::KEY);
        }
        line(self.buf, field, 0, &format!("{typed}▏"), bold(theme::INK));
    }

    fn name(&mut self, a: &Account, tone: Color) {
        let (name_y, wide) = (self.form.name, self.inside.width);
        let is_leaving = is_leaving(self.app, a);
        let has_switch = !is_leaving && !(a.selected && trouble_of(self.app, a).is_some());
        let room = wide - SWITCH - 1;
        let name = fitting(&name_of(a), room.into());
        let long = width(&name) as u16;
        let at = self.row(name_y);
        if self.is_chosen && is_flat(self.app.depth) {
            ground(self.buf, column(at, 0, long), theme::RAISED);
        }
        line(self.buf, at, 0, &name, bold(tone));
        let end = at.right();
        let switch = Rect::new(end - SWITCH, at.y, SWITCH, 1);
        if has_switch {
            self.switch(switch, a.selected);
        } else if !is_leaving {
            right(self.buf, switch, 0, "paused", ink(theme::QUIET));
        }
        if !is_leaving {
            self.presses.push((switch, At::Switch(a.id.clone())));
            // Its key stands before it where there is room, and at the foot anyway.
            if self.is_chosen && wide >= long + SWITCH + 9 {
                let at = (end - SWITCH - 8, at.y);
                self.key(at, KeyCode::Char(' '), ("space", ""));
            }
        }
    }

    fn whose(&mut self, a: &Account) {
        let (name_y, wide) = (self.form.name, usize::from(self.inside.width));
        let whose = whose(self.app, a, wide);
        self.left(name_y + 1, &whose, ink(theme::QUIET));
        // Where that is too long it is only who.
        let app = self.app;
        let who = |room: usize| {
            let whole = who_is_on(app, a).filter(|who| width(who) + 2 <= room);
            whole.or_else(|| who_with(&app.view, &a.id))
        };
        let [_, mut far] = how_far(app, a).unwrap_or_default();
        let y = name_y + 2;
        let room = |far: &str| wide.saturating_sub(width(far) + 2);
        let fits = |far: &str| who(room(far)).is_some_and(|who| width(&who) + 2 <= room(far));
        // A time that is tomorrow has its day, and is longer.
        let is_long = !fits(&far) && (who(wide).is_some() || width(&far) > wide);
        if let Some((word, _)) = far.split_once(" until ").filter(|_| is_long) {
            far = word.to_string();
        }
        let (room, is_beside) = (room(&far), fits(&far));
        if let Some(who) = who(if is_beside { room } else { wide }) {
            self.left(y, &format!("● {who}"), ink(theme::QUIET));
            if is_beside {
                self.right(y, &far, ink(theme::QUIET));
            }
        } else if width(&far) <= wide {
            self.left(y, &far, ink(theme::QUIET));
        }
    }

    /// The knob is at one end and the word in the free part, so it can be told without its colour.
    fn switch(&mut self, at: Rect, is_on: bool) {
        if is_flat(self.app.depth) {
            let words = if is_on { "[on  █]" } else { "[█ off]" };
            line(self.buf, at, 0, words, bold(theme::INK));
            return;
        }
        let (tone, word, knob) = match is_on {
            true => (theme::ON, ("on", 1), (5, theme::KNOB)),
            false => (theme::OFF, ("off", 3), (0, theme::GREY)),
        };
        ground(self.buf, at, tone);
        line(self.buf, column(at, word.1, 3), 0, word.0, bold(WHITE));
        line(self.buf, column(at, knob.0, 2), 0, "██", ink(knob.1));
    }

    /// The first limit: the large thing of the tile.
    fn first(&mut self, name: &str, limit: Option<&Limit>, is_on: bool, asks: &str) {
        let form = self.form;
        let is_unclear = asks.ends_with("which");
        let when = match limit {
            Some(_) if is_unclear && form.is_large => String::new(),
            Some(_) if is_unclear => asks.to_string(),
            Some(limit) => limit.resets(false),
            None => String::new(),
        };
        let label = if is_on { theme::INK } else { theme::SOFT };
        self.left(form.label, name, bold(label));
        if is_unclear && form.is_large {
            let after = column(self.row(form.label), width(name) as u16, self.inside.width);
            line(self.buf, after, 0, &format!(", {asks}"), ink(theme::QUIET));
        }
        let is_used_up = limit.is_some_and(Limit::is_used_up);
        if !form.is_large {
            self.number(form.label, limit, is_on, asks);
            if form.has_times && !is_used_up {
                self.right(form.bar + 1, &when, ink(theme::QUIET));
            }
        } else if let Some(limit) = limit.filter(|_| is_used_up) {
            return self.empty(limit, is_on);
        } else if let Some(limit) = limit {
            self.right(form.label, &when, ink(theme::QUIET));
            let tone = limit.tone(is_on);
            let at = self.inside;
            self.large(
                at,
                form.label + 1,
                limit.used,
                (tone, mix(tone, theme::RAISED, 0.42)),
            );
        } else {
            self.left(form.label + 2, asks, ink(theme::QUIET));
        }
        if let Some(limit) = limit.filter(|_| is_used_up) {
            return self.used_up(form.bar, limit, is_on);
        }
        // Without a line of air under the number half a line of it stands there.
        let has_air = !form.is_large || form.bar > form.label + 4;
        for y in 0..form.rows {
            let sign = if y == 0 && !has_air { HALF } else { FULL };
            self.meter(form.bar + y, limit, is_on, sign);
        }
    }

    /// Nothing where nothing is known: an empty bar would say that all is used.
    fn meter(&mut self, y: u16, limit: Option<&Limit>, is_on: bool, sign: &'static str) {
        if let Some(limit) = limit {
            let meter = Meter::new(limit, is_on, sign, self.inside.width, self.app.depth);
            let at = self.row(y);
            draw_lines(self.buf, at, &[Line::from(meter.cells())]);
        }
    }

    /// A limit that the plan does not have, in the place of the first one: nothing to count, no bar.
    fn no_limit(&mut self, name: &str, is_on: bool) {
        let form = self.form;
        let (label, tone) = match is_on {
            true => (theme::INK, heat_ink(0.0)),
            false => (theme::SOFT, theme::GREY),
        };
        self.left(form.label, name, bold(label));
        if !form.is_large {
            return self.right(form.label, NO_LIMIT, bold(tone));
        }
        for (y, words) in (form.label + 1..).zip(ENDLESS) {
            self.left(y, words, ink(tone));
        }
        let after = width(ENDLESS[0]) as u16 + 2;
        let after = column(self.row(form.label + 3), after, self.inside.width);
        let soft = mix(tone, theme::RAISED, 0.42);
        line(self.buf, after, 0, NO_LIMIT, bold(soft));
    }

    /// The week: one quiet line, and its bar under it. When little of it is left it weighs as much
    /// as the 5 hours: it stops the account for longer.
    fn week(&mut self, limit: Option<&Limit>, is_on: bool, asks: &str) {
        let form = self.form;
        let is_near = is_on && limit.is_some_and(|l| l.left() <= NEAR);
        let label = match is_near {
            true => bold(theme::INK),
            false => ink(theme::SOFT),
        };
        self.left(form.week, "Week", label);
        let is_used_up = limit.is_some_and(Limit::is_used_up);
        let when = limit.filter(|_| !is_used_up).map(|l| l.resets(true));
        let when = when.unwrap_or_default();
        if form.is_large {
            let (words, style) = match limit {
                Some(limit) => (written(limit.used), bold(limit.tone(is_on))),
                None => (asks.to_string(), ink(theme::QUIET)),
            };
            let after = column(self.row(form.week), 6, self.inside.width);
            line(self.buf, after, 0, &words, style);
            self.right(form.week, &when, ink(theme::QUIET));
        } else {
            self.number(form.week, limit, is_on, asks);
            if form.has_times {
                self.right(form.week + 2, &when, ink(theme::QUIET));
            }
        }
        if let Some(limit) = limit.filter(|_| is_used_up) {
            return self.used_up(form.week + 1, limit, is_on);
        }
        let sign = if is_near { HALF } else { THICK };
        self.meter(form.week + 1, limit, is_on, sign);
    }

    fn number(&mut self, y: u16, limit: Option<&Limit>, is_on: bool, asks: &str) {
        match limit {
            Some(limit) => self.right(y, &written(limit.used), bold(limit.tone(is_on))),
            None => self.right(y, asks, ink(theme::QUIET)),
        }
    }

    /// `39% LEFT` in large signs, or the word small where it does not fit.
    fn large(&mut self, at: Rect, y: u16, used: f64, (tone, soft): (Color, Color)) {
        let number = format!("{}%", percent_left(used));
        let after = 4 * number.len() as u16;
        for (y, words) in (y..).zip(large(&number)) {
            line(self.buf, level(at, y, 1), 0, &words, ink(tone));
        }
        if after + 2 + 15 <= at.width {
            for (y, words) in (y..).zip(large("LEFT")) {
                let at = column(level(at, y, 1), after + 2, at.width);
                line(self.buf, at, 0, &words, ink(soft));
            }
        } else {
            let at = column(level(at, y + 2, 1), after, at.width);
            line(self.buf, at, 0, "left", bold(soft));
        }
    }

    fn reds(&mut self, area: Rect, is_on: bool) {
        for x in 0..area.width {
            ground(self.buf, column(area, x, 1), red(x, area.width, is_on));
        }
    }

    /// Used up: one red field and no bar.
    fn empty(&mut self, limit: &Limit, is_on: bool) {
        let form = self.form;
        // Its words have a line of air under them where there is one before the week.
        let end = (form.bar + form.rows).max(form.label + 7).min(form.week);
        let field = level(self.inside, form.label + 1, end - form.label - 1);
        self.reds(field, is_on);
        let air = field.height.saturating_sub(5) / 2;
        let at = inset(field, 1 + air);
        self.large(at, air, limit.used, (WHITE, WHITE));
        let mut words = limit.used_up();
        if let Some((_, left)) = &limit.again {
            let left = format!(", resets in {left}");
            if width(&words) + width(&left) <= at.width.into() {
                words += &left;
            }
        }
        line(self.buf, at, air + 4, &words, bold(WHITE));
    }

    /// The same where there is little room.
    fn used_up(&mut self, y: u16, limit: &Limit, is_on: bool) {
        let has_two = !self.form.is_large && self.form.has_times;
        let field = level(self.inside, y, 1 + u16::from(has_two));
        self.reds(field, is_on);
        let at = inset(field, 1);
        line(self.buf, at, 0, &limit.used_up(), bold(WHITE));
        if let Some((_, left)) = limit.again.as_ref().filter(|_| has_two) {
            line(self.buf, at, 1, &format!("resets in {left}"), ink(WHITE));
        }
    }

    /// The free tile. When it is chosen it holds the vendors.
    fn add(&mut self) {
        let at = self.whole;
        let is_low = self.is_chosen && at.height < 6;
        if !is_low {
            let tone = if self.is_chosen {
                theme::SOFT
            } else {
                theme::EDGE
            };
            frame(self.buf, at, tone, true);
        }
        let middle = at.x + at.width / 2;
        if !self.is_chosen {
            let y = at.y + (at.height / 2).saturating_sub(1);
            put(
                self.buf,
                (middle - 10, y),
                16,
                "+ Add an account",
                bold(theme::NAME),
            );
            self.key((middle + 7, y), KeyCode::Char('a'), ("a", ""));
            return;
        }
        let gap = if at.height >= 12 { 2 } else { 1 };
        let mut high = 2 + 3 * gap;
        let notes = notes_in(at);
        if !notes.is_empty() {
            high += notes.len() as u16 + 1;
        }
        let mut y = at.y + ((at.height + 1).saturating_sub(high) / 2).max(u16::from(!is_low));
        put(
            self.buf,
            (middle - 9, y),
            14,
            "Add an account",
            bold(theme::INK),
        );
        y += if at.height >= 8 { 2 } else { 1 };
        for (i, vendor) in VENDORS.into_iter().enumerate() {
            let place = Rect::new(middle - 10, y, 20, 1);
            self.vendor(place, i, &format!("+ {}", shown(vendor)));
            y += gap;
        }
        let x = middle.saturating_sub(18).max(at.x + 3);
        for (y, words) in (y + 2 - gap..at.bottom() - 1).zip(notes) {
            put(self.buf, (x, y), at.width - 4, &words, ink(theme::SOFT));
        }
    }

    fn vendor(&mut self, place: Rect, i: usize, words: &str) {
        let is_chosen = self.app.vendor == i;
        button(self.buf, place, 1, words, is_chosen, None);
        self.presses.push((place, At::Vendor(i)));
    }
}

/// What to know, where the free tile has room for it.
fn notes_in(at: Rect) -> Vec<String> {
    let lines = wrap(NOTE, usize::from(at.width.max(6) - 5));
    match usize::from(at.height) >= 12 + lines.len() {
        true => lines,
        false => Vec::new(),
    }
}

/// A name in so many cells: what stands behind the vendor is what tells it apart.
fn fitting(name: &str, room: usize) -> String {
    match name.split_once(' ') {
        Some((vendor, own)) if width(name) > room => {
            let vendor = cut(vendor, room.saturating_sub(width(own) + 1).max(2));
            let left = room.saturating_sub(width(&vendor) + 1);
            format!("{vendor} {}", cut(own, left))
        }
        _ => cut(name, room),
    }
}

/// An edge with round corners: a whole one, or in dashes for a place that is free. They are as long
/// on every side, and one lies around each corner; what is over is in the middle.
pub(super) fn frame(buf: &mut Buffer, at: Rect, tone: Color, is_dashed: bool) {
    if at.width < 2 || at.height < 2 {
        return;
    }
    // Half cells, from the middle of one corner to the middle of the next. A line is as high as two
    // cells are wide.
    let is_lit = |half: u16, cells: u16, unit: u16| {
        let from = half.min(2 * cells - 3 - half);
        !is_dashed || (from + unit) % (3 * unit) < 2 * unit
    };
    let sign = |i: u16, cells: u16, unit: u16, [both, first, last]: [&'static str; 3]| match (
        is_lit(2 * i - 1, cells, unit),
        is_lit(2 * i, cells, unit),
    ) {
        (true, true) => both,
        (true, false) => first,
        (false, true) => last,
        (false, false) => " ",
    };
    let (right, bottom) = (at.right() - 1, at.bottom() - 1);
    let mut draw = |x, y, sign| _ = put(buf, (x, y), 1, sign, ink(tone));
    for (x, y, corner) in [
        (at.x, at.y, "╭"),
        (right, at.y, "╮"),
        (at.x, bottom, "╰"),
        (right, bottom, "╯"),
    ] {
        draw(x, y, corner);
    }
    for i in 1..at.width - 1 {
        let sign = sign(i, at.width, 2, ["─", "╴", "╶"]);
        draw(at.x + i, at.y, sign);
        draw(at.x + i, bottom, sign);
    }
    for i in 1..at.height - 1 {
        // A single line would be a hole.
        let sign = match at.height {
            3 if is_dashed => "╎",
            _ => sign(i, at.height, 1, ["│", "╵", "╷"]),
        };
        draw(at.x, at.y + i, sign);
        draw(right, at.y + i, sign);
    }
}

/// A tile whose edge runs through the middle of its cells, as that of a [`frame`] does.
pub(super) fn solid(buf: &mut Buffer, at: Rect, depth: Depth, is_raised: bool) {
    if is_flat(depth) {
        return frame(buf, at, theme::SOFT, false);
    }
    let tone = ground_of(depth, is_raised);
    for (x, y) in cells(at.intersection(buf.area)) {
        let across = (x == at.x, x + 1 == at.right());
        let sign = match (y == at.y, y + 1 == at.bottom(), across) {
            (true, _, (true, _)) => "▗",
            (true, _, (_, true)) => "▖",
            (true, ..) => "▄",
            (_, true, (true, _)) => "▝",
            (_, true, (_, true)) => "▘",
            (_, true, _) => "▀",
            (_, _, (true, _)) => "▐",
            (_, _, (_, true)) => "▌",
            _ => {
                buf[(x, y)].set_bg(tone);
                continue;
            }
        };
        put(buf, (x, y), 1, sign, ink(tone));
    }
}

/// Something to press. The chosen one is turned around on every terminal.
fn button(buf: &mut Buffer, at: Rect, pad: u16, words: &str, is_chosen: bool, rest: Option<Color>) {
    let style = match is_chosen {
        true => {
            ground(buf, at, CHOSEN);
            bold(ON_CHOSEN)
        }
        false => ink(rest.unwrap_or(theme::INK)),
    };
    line(buf, at, 0, &" ".repeat(at.width.into()), style);
    line(buf, inset(at, pad), 0, words, style);
}

// ------------------------------------------------------------------------------------- the page

/// All accounts at once, as large as there is room. `area` is the window, of which the first two
/// lines are not the tiles'.
pub(super) fn accounts(app: &mut App, buf: &mut Buffer, area: Rect) {
    let all = app.accounts_in_order();
    // Before the first key the first one is chosen, also when others appear above it.
    if app.chosen.id().is_some() {
        app.chosen.follow(&app.tiles());
    }
    let chosen = app.chosen.index();
    let has_parts = app.has_parts();
    if !has_parts {
        let title = "Which accounts may I use?";
        put(
            buf,
            (area.x + 3, area.y),
            area.width - 4,
            title,
            bold(theme::INK),
        );
    }
    let looks = |app: &App, buf: &mut Buffer, y: u16| {
        if app.looks {
            let words = "Looking for accounts on this computer";
            let at = (area.x + 3, area.y + y);
            put(buf, at, area.width - 4, words, ink(theme::QUIET));
        }
    };
    // The light of the tabs may be in the second line, and the third is free where there is air.
    let under_tabs = if has_parts { 2 } else { 1 };
    if all.is_empty() {
        looks(app, buf, under_tabs);
        return vendors(app, buf, area);
    }

    // The lines under the keys are as many as the longest of them needs, so that no tile moves when
    // another one is chosen.
    let wide = area.width - 6;
    let of = |high: u16| {
        let layout = Layout::new(level(area, 0, high), all.len() + 1, chosen, app.chosen.top);
        let form = Form::new(layout.place.width, layout.place.height);
        (layout, form)
    };
    let says = |tile: usize, layout: &Layout, form: &Form| {
        let (whole, inside) = form.areas(layout.place);
        let says = match all.get(tile) {
            Some(a) => also(app, a, form, inside.width),
            None if notes_in(whole).is_empty() => vec![(NOTE.to_string(), ink(theme::QUIET))],
            None => Vec::new(),
        };
        let says = says.into_iter().enumerate();
        let spaced = says.map(|(i, (words, style))| {
            let gap = if i > 0 { "  " } else { "" };
            (format!("{gap}{words}"), style)
        });
        flow(&spaced.collect::<Vec<_>>(), wide.into())
    };
    // They take no room from the tiles that would cost these what they hold.
    let holds = |form: &Form| (form.is_large, form.has_times, form.rows, form.foot > 0);
    let (layout, form) = of(area.height);
    let longest = (0..=all.len()).map(|i| says(i, &layout, &form).len()).max();
    let most = (area.height - 4 - LEAST).clamp(1, area.height / 5);
    let most = most.min(longest.unwrap_or(1) as u16).max(1);
    let is_same = |under: &u16| {
        let (other, its) = of(area.height + 1 - under);
        holds(&its) == holds(&form) && other.seen == layout.seen
    };
    let under = (1..=most).rev().find(is_same).unwrap_or(1);
    let (layout, form) = of(area.height + 1 - under);
    let lines = says(chosen, &layout, &form);
    app.chosen.top = layout.first;
    app.across = layout.across;
    if area.y + under_tabs < layout.place.y {
        looks(app, buf, under_tabs);
    }

    let mut presses = Vec::new();
    for i in 0..=all.len() {
        let Some(place) = layout.at(i) else { continue };
        let (whole, inside) = form.areas(place);
        let is_chosen = i == chosen;
        if i < all.len() || is_chosen {
            ground(buf, whole, ground_of(app.depth, is_chosen));
        }
        let mut tile = Tile {
            app,
            buf,
            form: &form,
            whole,
            inside: level(inside, 0, form.high),
            is_chosen,
            typed: match &app.front {
                Front::Naming(_, typed, _) if is_chosen => Some(typed.clone()),
                _ => None,
            },
            presses: Vec::new(),
        };
        let id = match all.get(i) {
            Some(a) => {
                tile.account(a);
                a.id.clone()
            }
            None => {
                tile.add();
                ADD.to_string()
            }
        };
        presses.append(&mut tile.presses);
        presses.push((whole, At::Tile(id)));
    }
    if layout.rows > layout.seen {
        let high = layout.seen as u16 * layout.place.height;
        let bar = Rect::new(area.right() - 3, layout.place.y, 1, high);
        let (of, at) = (layout.rows * usize::from(layout.place.height), layout.first);
        scrollbar(buf, bar, at * usize::from(layout.place.height), of);
    }

    // A low window has no line to spare beside a question.
    let is_asking = matches!(app.front, Front::Asking(_));
    let under = if is_asking && area.height < 24 {
        1
    } else {
        under
    };
    let foot = level(area, 0, area.height - under);
    if let (Front::Asking(question), Some(place)) = (app.front.clone(), layout.at(chosen)) {
        let behind = Rect {
            y: layout.place.y,
            height: foot.bottom() - 1 - layout.place.y,
            ..area
        };
        fx::dim(buf, behind, 0.62);
        let whole = form.areas(place).0;
        app.places = ask(app, buf, foot, whole, form.pad, &question);
        return keys(app, buf, foot, 2 + form.pad, &answers_keys(area.width));
    }
    // While a name is typed only its own two keys can be pressed there, and the tabs.
    if !matches!(app.front, Front::Naming(..)) {
        app.places.append(&mut presses);
    }
    keys(
        app,
        buf,
        foot,
        2 + form.pad,
        &page_keys(app, all.get(chosen), area.width),
    );
    let at = column(level(area, area.height - under, under), 2 + form.pad, wide);
    let skip = app.scroll.fit(lines.len(), under);
    draw_lines(buf, at, &lines[skip..]);
    scrollbar(buf, at, skip, lines.len());
}

/// While there is no account: what to add first, large, with what to know before.
fn vendors(app: &mut App, buf: &mut Buffer, area: Rect) {
    let depth = app.depth;
    let is_large = area.width >= 76 && area.height >= 20;
    let mut presses = Vec::new();
    let mut under = level(area, 3, area.height - 5);
    if is_large {
        let wide = ((area.width - 4) / 3).min(54);
        let high = (area.height * 2 / 5).clamp(9, 17);
        for (i, vendor) in (0..).zip(VENDORS) {
            let is_chosen = app.vendor == usize::from(i);
            let whole = Rect::new(area.x + 2 + i * wide, area.y + 3, wide - 2, high);
            if is_chosen && !is_flat(depth) {
                ground(buf, whole, theme::RAISED);
            }
            let tone = if is_chosen { theme::SOFT } else { theme::EDGE };
            frame(buf, whole, tone, true);
            let sign = if high >= 13 { &PLUS[..] } else { &PLUS[1..4] };
            let above = sign.len() as u16;
            let y = whole.y + (high - above - 4) / 2;
            let middle = whole.x + whole.width / 2;
            for (y, words) in (y..).zip(sign) {
                for (x, c) in (0..).zip(words.chars()) {
                    let tone = match is_chosen {
                        true => heat(f64::from(x) / 12.0),
                        false => theme::GREY,
                    };
                    put(
                        buf,
                        (middle - 5 + x, y),
                        1,
                        c.encode_utf8(&mut [0; 4]),
                        ink(tone),
                    );
                }
            }
            let name = shown(vendor);
            let long = width(name) as u16 + 4;
            let place = Rect::new(middle - long / 2, y + above + 1, long, 1);
            button(buf, place, 2, name, is_chosen, Some(theme::NAME));
            if is_chosen {
                let at = (middle - 8, y + above + 3);
                key(buf, at, ("enter", "sign in"), app);
            }
            presses.push((whole, At::Vendor(i.into())));
        }
        under = level(area, high + 4, area.height - high - 6);
    } else {
        for (i, vendor) in (0..).zip(VENDORS) {
            let place = Rect::new(area.x + 2, under.y + i, 20, 1);
            let words = format!("+ {}", shown(vendor));
            button(buf, place, 1, &words, app.vendor == usize::from(i), None);
            presses.push((place, At::Vendor(i.into())));
        }
        under = level(under, 4, under.height);
    }
    let words = [
        NOTE,
        "",
        "hx does not see your password.",
        "You can add several, one for work and one of your own.",
    ];
    let at = column(under, 3, area.width - 6);
    let lines: Vec<(String, Color)> = words
        .iter()
        .zip([theme::SOFT, theme::QUIET, theme::QUIET, theme::QUIET])
        .flat_map(|(w, tone)| wrap(w, at.width.into()).into_iter().map(move |w| (w, tone)))
        .collect();
    let has_air = lines.len() <= usize::from(at.height);
    let lines = lines
        .into_iter()
        .filter(|(words, _)| has_air || !words.is_empty());
    for (y, (words, tone)) in (0..at.height).zip(lines) {
        line(buf, at, y, &words, ink(tone));
    }
    app.places = presses;
    keys(
        app,
        buf,
        level(area, 0, area.height - 1),
        3,
        &page_keys(app, None, area.width),
    );
}

type Keys = Vec<(&'static str, &'static str)>;

fn arrows(wide: u16) -> (&'static str, &'static str) {
    let words = if wide >= 100 {
        "arrows or mouse"
    } else {
        "arrows"
    };
    (words, "choose")
}

fn answers_keys(wide: u16) -> Keys {
    let mut keys = vec![arrows(wide), ("enter", "do it"), ("esc", "change nothing")];
    if wide < 60 {
        keys.remove(0);
    }
    keys
}

/// What the keys do for the chosen account, or for the free tile.
fn page_keys(app: &App, a: Option<&Account>, wide: u16) -> Keys {
    if matches!(app.front, Front::Naming(..)) {
        return vec![("enter", "save"), ("esc", "cancel")];
    }
    let mut keys = vec![arrows(wide)];
    let Some(a) = a else {
        let opens = if wide >= 60 {
            "opens its sign-in"
        } else {
            "sign in"
        };
        keys.push(("enter", opens));
        keys.push(app.way_back());
        return keys;
    };
    if !is_leaving(app, a) {
        if !a.signed_in {
            keys.push(("enter", "sign in"));
        } else if !app.has_parts() && app.can_go_on() {
            keys.push(("enter", "go on"));
        }
        keys.push(match a.selected {
            true if who_with(&app.view, &a.id).is_some() => ("space", "turn off, asks first"),
            true => ("space", "turn off"),
            false => ("space", "turn on"),
        });
    }
    if !app.removing.contains_key(&a.id) {
        keys.push(match a.removal {
            Some(_) => ("x", "tries again"),
            None if a.already_here => ("x", "can't remove"),
            None => ("x", "remove"),
        });
    }
    if !is_leaving(app, a) {
        keys.push(("r", "rename"));
    }
    keys.extend([("a", "add"), app.way_back()]);
    let need = |keys: &Keys| {
        let each = keys.iter().map(|(key, does)| width(key) + width(does) + 4);
        each.sum::<usize>() - 3
    };
    let room = usize::from(wide) - 6;
    // The arrows are the first that need no words.
    if need(&keys) > room {
        keys.remove(0);
    }
    let space = if a.selected { "off" } else { "on" };
    let stays = a.already_here.then_some(("x", "stays"));
    for (key, short) in stays.into_iter().chain([("space", space)]) {
        if need(&keys) > room {
            let its = keys.iter_mut().filter(|(k, _)| *k == key);
            its.for_each(|(_, does)| *does = short);
        }
    }
    // It is needed least often.
    if need(&keys) > room {
        keys.retain(|(key, _)| *key != "r");
    }
    keys
}

/// The keys at the last line of `area`, or what just happened. They can be pressed there too.
fn keys(app: &mut App, buf: &mut Buffer, area: Rect, left: u16, keys: &Keys) {
    let at = column(area, left, area.width - left - 3);
    let words = app.busy.as_deref();
    let words = words.or(app.note.as_deref()).or(app.fault.as_deref());
    if let Some(words) = words {
        let lines = wrap(words, at.width.into());
        let high = (lines.len() as u16).min(area.height);
        let top = area.height - high;
        clear(buf, level(area, top, high), theme::BG);
        for (y, words) in (top..).zip(lines) {
            line(buf, at, y, &words, ink(theme::INK));
        }
        return;
    }
    let mut x = 0;
    for (key, does) in keys {
        let wide = (width(key) + 1 + width(does)) as u16;
        if x + wide > at.width {
            continue;
        }
        let place = column(level(at, at.height - 1, 1), x, wide);
        let words = [
            (*key, bold(theme::INK)),
            (" ", ink(theme::QUIET)),
            (*does, ink(theme::QUIET)),
        ];
        spans(buf, place, 0, &words);
        let mut letters = key.chars();
        let code = match (*key, letters.next(), letters.next()) {
            ("space", ..) => Some(KeyCode::Char(' ')),
            ("enter", ..) => Some(KeyCode::Enter),
            ("esc", ..) => Some(KeyCode::Esc),
            ("tab", ..) => Some(KeyCode::Tab),
            (_, Some(letter), None) => Some(KeyCode::Char(letter)),
            _ => None,
        };
        app.places.extend(code.map(|code| (place, At::Key(code))));
        x += wide + 3;
    }
}

/// What the owner is asked, and the answers. The first one changes the least.
fn asked(app: &App, question: &Question) -> (String, Vec<String>, &'static [&'static str]) {
    let name = app.view.name_of(&question.of);
    let who = who_with(&app.view, &question.of);
    let is = match who.as_deref() {
        Some("Keeper" | "1 worker") => "is",
        _ => "are",
    };
    let at_work = who.map(|who| format!("{who} {is} at work on it."));
    match question.asks {
        Asks::Remove => {
            let asked = app.asked.get(&question.of);
            let address = asked.and_then(|asked| asked.address.clone());
            let mut says = vec![
                address.unwrap_or_default(),
                "hx signs it out and forgets it.".to_string(),
                at_work.unwrap_or_default(),
                // This window knows of the agents of its own goal only.
                "What runs on it stops in every project. The work is kept.".to_string(),
                "Your account at the vendor stays as it is.".to_string(),
            ];
            says.retain(|words| !words.is_empty());
            (format!("Remove {name}?"), says, &["Keep it", "Remove it"])
        }
        Asks::TurnOff => {
            let says = vec![
                at_work.unwrap_or_default(),
                "This counts in every project.".to_string(),
                "The work is kept either way.".to_string(),
            ];
            let answers = &["Let them finish", "Stop them now", "Leave it on"];
            (format!("Turn {name} off?"), says, answers)
        }
    }
}

/// Stands where the tile of the account stood. Returns where each answer is.
fn ask(
    app: &App,
    buf: &mut Buffer,
    room: Rect,
    tile: Rect,
    pad: u16,
    question: &Question,
) -> Vec<(Rect, At)> {
    let (title, mut says, answers) = asked(app, question);
    let long = answers.iter().map(|a| width(a) as u16).max().unwrap_or(0) + 4;
    // How it stands in a field of this width: its lines, whether the answers share one, its height.
    let fit = |says: &[String], wide: u16, has_air: bool| {
        let inside = wide - 2 * pad;
        // The end of a name can be what tells it apart.
        let title = wrap(&title, inside.into());
        let says: Vec<String> = says.iter().flat_map(|w| wrap(w, inside.into())).collect();
        let row: u16 = answers.iter().map(|a| width(a) as u16 + 6).sum();
        let is_row = row - 2 <= inside;
        let rows = match answers.len() as u16 {
            _ if is_row => 1,
            all if has_air => 2 * all - 1,
            all => all,
        };
        let high = 1 + (title.len() + says.len()) as u16 + rows + 3 * u16::from(has_air);
        (title, says, is_row, high)
    };
    let most = room.height - 3;
    let has_air = tile.height >= 12 && fit(&says, tile.width, true).3 <= most;
    // In a low window it takes more of the width.
    let wide = match fit(&says, tile.width, has_air).3 <= most {
        true => tile.width,
        false => (room.width - 4).min(60),
    };
    // The answers are always in sight.
    while says.len() > 1 && fit(&says, wide, has_air).3 > most {
        says.pop();
    }
    let (title, says, is_row, high) = fit(&says, wide, has_air);
    let high = high.max(tile.height).min(most);
    let at = Rect {
        x: tile.x.min(room.right() - 2 - wide),
        y: tile.y.min(room.y + 1 + most - high).max(room.y + 1),
        width: wide,
        height: high,
    };
    let is_flat = is_flat(app.depth);
    clear(buf, at, if is_flat { theme::BG } else { theme::RAISED });
    if is_flat {
        frame(buf, at, theme::SOFT, false);
    }
    let inside = inset(at, pad);
    let air = u16::from(has_air);
    let mut y = air;
    for words in &title {
        line(buf, inside, y, words, bold(theme::INK));
        y += 1;
    }
    y += air;
    for words in &says {
        line(buf, inside, y, words, ink(theme::SOFT));
        y += 1;
    }
    y += 1;
    let mut x = 0;
    let mut places = Vec::new();
    for (i, words) in answers.iter().enumerate() {
        let wide = if is_row {
            width(words) as u16 + 4
        } else {
            long
        };
        let place = column(level(inside, y, 1), x, wide);
        if !is_flat {
            ground(buf, place, theme::KEY);
        }
        let tone = if i == 1 { theme::SURE } else { theme::INK };
        button(buf, place, 2, words, i == question.at, Some(tone));
        places.push((place, At::Answer(i)));
        match is_row {
            true => x += wide + 2,
            false => y += 1 + air,
        }
    }
    places
}

// ------------------------------------------------------------------------------ beside the talk

/// How much of the accounts is left, in `most` lines at most: each with its limits under its name.
/// Where there is no room the air goes first, then the numbers of those that are off, and then each
/// has one line.
pub(super) fn beside(app: &App, wide: usize, most: usize, with_air: bool) -> Vec<Line<'static>> {
    let mut all = app.accounts_in_order();
    all.retain(|a| a.removal.is_none());
    for (has_air, has_all) in [(true, true), (false, true), (false, false)] {
        let mut lines: Vec<Line> = Vec::new();
        for a in &all {
            if has_air && !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.extend(with_limits(app, a, wide, has_all || a.selected));
        }
        if lines.len() <= most && (!has_air || with_air) {
            return lines;
        }
    }
    let mut lines = vec![Line::styled("Left", ink(theme::FAINT))];
    lines.extend(all.iter().map(|a| in_one_line(app, a, wide)));
    if lines.len() > most {
        let left = lines.len() - most.max(2) + 1;
        lines.truncate(most.max(2) - 1);
        let more = format!("and {left} more");
        lines.push(Line::styled(more, ink(theme::FAINT)));
    }
    lines
}

/// Whether a limit of an account that is on is used up.
pub(super) fn has_used_up(app: &App) -> bool {
    let is_over = |a: &Account| match limits_of(app, a) {
        Limits::One(limit) => limit.is_used_up(),
        Limits::Week(week) => week.is_some_and(|l| l.is_used_up()),
        Limits::Both(both) => both.iter().flatten().any(Limit::is_used_up),
    };
    // A tool can end a session at a limit before its number says so.
    let is_closed = |a: &Account| {
        let closed = a.limits.closed.get("");
        closed.is_some_and(|c| c.until > app.now && c.why == LIMIT_REACHED)
    };
    let mut all = app.view.accounts.iter();
    all.any(|a| is_over(a) || is_closed(a))
}

/// Words at both ends of a line.
fn two_ends(left: Vec<Span<'static>>, last: Span<'static>, wide: usize) -> Line<'static> {
    let mut line = Line::from(left);
    let gap = wide.saturating_sub(line.width() + last.width());
    line.push_span(Span::raw(" ".repeat(gap)));
    line.push_span(last);
    line
}

fn name_beside(a: &Account, room: usize) -> Span<'static> {
    let style = match a.selected {
        true => bold(theme::NAME),
        false => ink(theme::GREY),
    };
    Span::styled(fitting(&name_of(a), room), style)
}

fn trouble_beside(app: &App, a: &Account) -> Option<Span<'static>> {
    let (title, _) = trouble_of(app, a)?;
    Some(Span::styled(title.to_lowercase(), ink(theme::WARN)))
}

fn with_limits(app: &App, a: &Account, wide: usize, has_limits: bool) -> Vec<Line<'static>> {
    let trouble = trouble_beside(app, a);
    let is_whole = trouble.is_some() || !has_limits;
    let off = || Span::styled("off", ink(theme::SOFT));
    let last = match (a.selected, trouble) {
        (_, Some(trouble)) => trouble,
        (false, None) => off(),
        (true, None) if a.outside_plan(app.now).is_some() => {
            Span::styled("stopped", ink(theme::SOFT))
        }
        (true, None) => Span::raw(""),
    };
    let name = name_beside(a, wide - last.width() - 1);
    let mut lines = vec![two_ends(vec![name], last, wide)];
    if is_whole {
        return lines;
    }
    let limits = limits_of(app, a);
    let limits = match limits {
        Limits::One(limit) => vec![("5h or week", Some(limit), a.selected)],
        Limits::Week(week) => {
            let is_over = week.as_ref().is_some_and(Limit::is_used_up);
            let tone = match a.selected && !is_over {
                true => heat_ink(0.0),
                false => theme::GREY,
            };
            let label = Span::styled("5 hours", ink(theme::SOFT));
            lines.push(two_ends(
                vec![label],
                Span::styled(NO_LIMIT, ink(tone)),
                wide,
            ));
            vec![("Week", week, a.selected)]
        }
        Limits::Both([five, week]) => {
            let is_over = week.as_ref().is_some_and(Limit::is_used_up);
            vec![
                ("5 hours", five, a.selected && !is_over),
                ("Week", week, a.selected),
            ]
        }
    };
    for (name, limit, is_on) in limits {
        let first = (width(name) + 1).max(8);
        let label = Span::styled(format!("{name:first$}"), ink(theme::SOFT));
        lines.push(match limit {
            None => {
                let asks = match is_being_asked(app, a) {
                    true => "checking…",
                    false => "not known",
                };
                two_ends(vec![label], Span::styled(asks, ink(theme::QUIET)), wide)
            }
            Some(limit) if limit.is_used_up() => {
                let room = wide - first;
                let words = format!(" {:<1$}", limit.used_up(), room - 1);
                let cells = words.chars().zip(0..).map(|(c, x)| {
                    let tone = red(x, room as u16, is_on);
                    Span::styled(c.to_string(), bold(WHITE).bg(tone))
                });
                Line::from([label].into_iter().chain(cells).collect::<Vec<_>>())
            }
            Some(limit) => {
                let is_small = name == "Week";
                let sign = if is_small { THICK } else { HALF };
                let meter = Meter::new(&limit, is_on, sign, (wide - first - 11) as u16, app.depth);
                let tone = limit.tone(is_on);
                let style = if is_small { ink(tone) } else { bold(tone) };
                let left = [label].into_iter().chain(meter.cells()).collect();
                two_ends(left, Span::styled(written(limit.used), style), wide)
            }
        });
    }
    lines
}

/// `Claude 1  5h 39 %  week 80 %`
fn in_one_line(app: &App, a: &Account, wide: usize) -> Line<'static> {
    let name = |last: usize| vec![name_beside(a, wide.saturating_sub(last + 1))];
    if let Some(trouble) = trouble_beside(app, a) {
        return two_ends(name(trouble.width()), trouble, wide);
    }
    let limits = match limits_of(app, a) {
        Limits::One(limit) => vec![("5h or week", Some(limit))],
        Limits::Week(week) => vec![("week", week)],
        Limits::Both([five, week]) => vec![("5h", five), ("week", week)],
    };
    if limits.iter().all(|(_, limit)| limit.is_none()) {
        let words = if a.selected { "not known" } else { "off" };
        let last = Span::styled(words, ink(theme::QUIET));
        return two_ends(name(last.width()), last, wide);
    }
    let mut last = Vec::new();
    for (name, limit) in limits {
        let gap = if last.is_empty() { "" } else { "  " };
        last.push(Span::styled(format!("{gap}{name} "), ink(theme::QUIET)));
        last.push(match limit {
            Some(limit) => {
                let tone = limit.tone(a.selected);
                Span::styled(format!("{:>3} %", limit.left()), ink(tone))
            }
            None => Span::styled("    –", ink(theme::QUIET)),
        });
    }
    let taken: usize = last.iter().map(Span::width).sum();
    let mut line = Line::from(name(taken));
    let gap = wide.saturating_sub(line.width() + taken);
    line.push_span(Span::raw(" ".repeat(gap)));
    line.spans.append(&mut last);
    line
}

/// `Claude 1 5h 39 % left`, for a window without room beside the talk. `None`: nothing is known.
pub(super) fn in_short(app: &App, a: &Account, wide: usize) -> Option<Line<'static>> {
    let (name, window) = a.limits.fullest(app.now)?;
    let of = match name {
        FIVE_HOURS => " 5h",
        WEEK => " week",
        _ => "",
    };
    let left = written(window.used);
    let name = fitting(
        &name_of(a),
        wide.saturating_sub(width(of) + 1 + width(&left)),
    );
    Some(Line::from(vec![
        Span::styled(format!("{name}{of} "), ink(theme::FAINT)),
        Span::styled(left, ink(heat_ink(window.used))),
    ]))
}

/// What a press on the lines beside the talk opens.
pub(super) const OPENS: At = At::Tab(Tab::Accounts);

#[cfg(test)]
mod tests {
    use super::*;

    fn meter(used: f64, wide: u16) -> Meter {
        let resets_at = None;
        let limit = Limit::new(&Window { used, resets_at }, Utc::now());
        Meter::new(&limit, true, FULL, wide, Depth::True)
    }

    #[test]
    fn number_and_bar_say_what_is_left() {
        for (used, words, left) in [
            (0.0, "100 % left", 60),
            (0.001, "99 % left", 59),
            (0.2, "80 % left", 48),
            (0.614, "39 % left", 23),
            (0.999, "1 % left", 1),
            (1.0, "0 % left", 0),
            (3.0, "0 % left", 0),
        ] {
            assert_eq!(written(used), words);
            assert_eq!(meter(used, 60).left(), left, "{used}");
        }
    }

    /// Like a battery: what is left stands at the left, in a colour that says how much that is. A
    /// full bar is blue to its end, and the last of it is red.
    #[test]
    fn the_bar_is_credits() {
        let lit = |used: f64| {
            let meter = meter(used, 20);
            let tones = meter.cells().into_iter().map(|cell| cell.style.fg);
            let tones: Vec<Color> = tones.flatten().collect();
            let (lit, out) = tones.split_at(meter.left().into());
            assert!(!lit.contains(&theme::UNLIT) && out.iter().all(|t| *t == theme::UNLIT));
            lit.iter().map(|t| rgb(*t)).collect::<Vec<_>>()
        };
        for used in [0.0, 0.01, 0.2] {
            assert!(lit(used).iter().all(|(r, _, b)| b > &(r + 100)), "{used}");
        }
        for used in [0.9, 0.97, 0.999] {
            assert!(lit(used).iter().all(|(r, _, b)| r > &(b + 50)), "{used}");
        }
    }

    #[test]
    fn every_tile_fits_in_its_place() {
        for w in 40..=200 {
            for h in 12..=60 {
                for all in 2..=21 {
                    let area = Rect::new(0, 0, w, h);
                    let layout = Layout::new(area, all, all - 1, 0);
                    let form = Form::new(layout.place.width, layout.place.height);
                    let at = layout.at(all - 1).expect("the chosen one is in sight");
                    let (whole, inside) = form.areas(at);
                    assert!(form.high < layout.place.height, "{w}x{h}, {all}");
                    assert!(
                        whole.right() < w && whole.bottom() <= h - 2,
                        "{w}x{h}, {all}"
                    );
                    assert!(inside.width >= 18, "{w}x{h}, {all}: {inside}");
                    let has_more = form.has_times && !form.is_large;
                    let last = form.week + if has_more { 2 } else { 1 };
                    assert!(form.foot.max(last) < form.high, "{w}x{h}, {all}");
                }
            }
        }
    }

    /// Without colours it is still seen what is on, what is left and what is chosen.
    #[test]
    fn all_can_be_told_apart_without_colours() {
        use ratatui::backend::TestBackend;
        use ratatui::style::Modifier;
        use ratatui::Terminal;

        let account = |id: &str, selected| Account {
            id: id.to_string(),
            vendor: hx_adapters::ProviderKind::Claude,
            signed_in: true,
            signed_in_at: None,
            signed_out_at: None,
            already_here: false,
            selected,
            stop: false,
            removal: None,
            name: None,
            limits: hx_adapters::accounts::Limits {
                windows: [(FIVE_HOURS.to_string(), window(0.5))].into(),
                ..Default::default()
            },
        };
        fn window(used: f64) -> Window {
            let resets_at = None;
            Window { used, resets_at }
        }
        let mut app = App::new(Utc::now());
        app.show(super::super::View {
            accounts: vec![account("claude-1", true)],
            others: vec![account("claude-2", false)],
            ..Default::default()
        });
        app.at_accounts = Some(super::super::By::Owner);
        let draw = |app: &mut App, (w, h)| {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let cells = &term.backend().buffer().content;
            let all: String = cells.iter().map(|c| c.symbol()).collect();
            let turned = cells
                .iter()
                .filter(|c| c.modifier.contains(Modifier::REVERSED));
            let turned: String = turned.map(|c| c.symbol()).collect();
            (all, turned.trim().to_string())
        };
        for depth in [Depth::None, Depth::Basic] {
            app.depth = depth;
            for size in [(160, 44), (80, 24), (60, 20)] {
                app.front = Front::Nothing;
                app.choose_tile(None);
                let (all, turned) = draw(&mut app, size);
                assert_eq!(turned, "Claude 1", "the chosen one");
                assert!(all.contains("[on  █]") && all.contains("[█ off]"), "{all}");
                let cells = |sign| all.matches(sign).count();
                assert!(cells(THICK) > 8 && cells(THIN) > 8, "{all}");
                app.choose_tile(Some("claude-2".to_string()));
                assert_eq!(draw(&mut app, size).1, "Claude 2");
                app.choose_tile(Some(ADD.to_string()));
                assert_eq!(draw(&mut app, size).1, "+ Claude");
                app.choose_tile(Some("claude-2".to_string()));
                for (at, answer) in [(0, "Keep it"), (1, "Remove it")] {
                    let (asks, of) = (Asks::Remove, "claude-2".to_string());
                    app.front = Front::Asking(Question { asks, of, at });
                    assert_eq!(draw(&mut app, size).1, answer);
                }
            }
        }
    }

    /// The owner's reader: longer dashes with a clear gap, even on all four sides.
    #[test]
    fn the_dashes_are_even() {
        let draw = |w, h| {
            let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
            let area = buf.area;
            frame(&mut buf, area, theme::EDGE, true);
            let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
            (0..h).map(row).collect::<Vec<_>>()
        };
        let all = draw(10, 7);
        assert_eq!(all[0], "╭╴╶─╴╶─╴╶╮");
        let side: String = all.iter().filter_map(|r| r.chars().next()).collect();
        assert_eq!(side, "╭╷╵│╷╵╰");
        for (w, h) in (2..60).flat_map(|w| (2..30).map(move |h| (w, h))) {
            let all = draw(w, h);
            let swap = |r: &String| {
                let r = r.chars().rev().map(|c| match c {
                    '╭' => '╮',
                    '╮' => '╭',
                    '╴' => '╶',
                    '╶' => '╴',
                    c => c,
                });
                r.collect::<String>()
            };
            assert_eq!(swap(&all[0]), all[0], "the same from both ends");
        }
        for (w, h) in [(0, 0), (1, 1), (1, 9), (9, 1)] {
            draw(w, h);
        }
    }

    #[test]
    fn a_long_name_keeps_what_tells_it_apart() {
        assert_eq!(fitting("Antigravity 12", 14), "Antigravity 12");
        assert_eq!(fitting("Antigravity 12", 11), "Antigra… 12");
        assert_eq!(fitting("Claude my work", 11), "Cl… my work");
        assert_eq!(fitting("ChatGPT number-eleven", 10), "C… number…");
    }
}
