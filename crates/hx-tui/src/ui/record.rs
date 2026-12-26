//! The page of one record: what it is, and whether it can be believed.
//!
//! The page is read once when it opens and never changes under the owner. Opening a neighbour
//! shows its page in the same window, and Esc goes back one.

mod read;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::actions::Act;
use crate::app::{App, Intent, Overlay, Purpose, Tone};
use crate::kit::{self, bold, column, ink, level, lift, line, pane, row, spans, Scroll, SEALED};
use crate::text::{capital, cut, number as quantity, signed, wrap};
use crate::theme;
use crate::viz::digits;

/// Width of the window that stands in front of a view.
pub(super) const WIDE: u16 = 84;
/// What a page shows before `m`.
const FACTS: usize = 5;
const LINKS: usize = 6;

/// A measured value and its error.
#[derive(Debug, Clone, PartialEq)]
struct Number {
    mean: f64,
    se: f64,
    /// The judge calls it a real gain.
    gain: bool,
    /// What kind of number it is, and what it counts: see [`worth`].
    origin: String,
    unit: Option<String>,
}

impl Number {
    fn new(mean: f64, se: f64) -> Self {
        Self {
            mean,
            se,
            gain: false,
            origin: String::new(),
            unit: None,
        }
    }

    /// The number itself, then what it is and how sure.
    fn words(&self) -> (String, String) {
        let exact = self.se <= 1e-9;
        match (self.origin.as_str(), &self.unit) {
            ("graded", _) => (
                format!("{:.0}%", (self.mean + 0.5) * 100.0),
                format!("of pairs prefer it, give or take {:.0}", self.se * 100.0),
            ),
            (_, Some(unit)) if exact => (signed(self.mean), unit.clone()),
            (_, None) if exact => (signed(self.mean), "every time".to_string()),
            (_, Some(unit)) => {
                let words = format!("{unit}, give or take {}", quantity(self.se));
                (signed(self.mean), words)
            }
            _ => (signed(self.mean), format!("give or take {:.2}", self.se)),
        }
    }
}

/// A record that this one names, or that names this one.
#[derive(Debug, Clone, PartialEq)]
struct Link {
    id: String,
    own: bool,
    words: String,
}

/// Everything a page says. Read once.
#[derive(Debug, Clone, Default, PartialEq)]
struct Record {
    id: String,
    kind: &'static str,
    title: String,
    /// How this record reads in the list of another one.
    short: String,
    number: Option<Number>,
    chance: Option<f64>,
    why: String,
    /// What could change a decision, the most important first.
    facts: Vec<(&'static str, String)>,
    more: Vec<(&'static str, String)>,
    links: Vec<Link>,
    /// For a ceiling, the verdict that won what is won of it.
    won_in: Option<String>,
    /// Neighbours under embargo. Counted, never named.
    hidden: usize,
    sealed: bool,
    /// Its leg reported something nobody expected.
    surprise: bool,
    waits: bool,
    /// The leg whose own words belong on this page.
    leg: Option<String>,
    /// Set for a question that can be put first: whether it is.
    pinned: Option<bool>,
    reopen: bool,
}

impl Record {
    fn new(id: &str, kind: &'static str, title: impl Into<String>) -> Self {
        let (id, title) = (id.to_string(), title.into());
        Self {
            short: title.clone(),
            id,
            kind,
            title,
            ..Self::default()
        }
    }

    /// All that may be said of a record behind the embargo.
    fn sealed(id: &str, kind: &'static str) -> Self {
        Self {
            sealed: true,
            why: "A blind comparison is under way, and knowing this result could tip it. It can \
                  be read as soon as there is a verdict."
                .to_string(),
            ..Self::new(id, kind, capital(SEALED))
        }
    }

    /// What this record rests on and what uses it: a few of each, or all.
    fn groups(&self, all: bool) -> [(&'static str, Vec<&Link>); 2] {
        let (own, used): (Vec<_>, Vec<_>) = self.links.iter().partition(|l| l.own);
        let room = if all { read::MOST } else { LINKS };
        let below = used.len().min(room - own.len().min(room / 2));
        let own = own.into_iter().take(room - below).collect();
        let used = used.into_iter().take(below).collect();
        [("Rests on", own), ("Used by", used)]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    page: Box<Record>,
    /// Everything is shown, not only what matters most.
    all: bool,
    chosen: usize,
    scroll: Scroll,
    /// Each neighbour shown and its line, as last drawn.
    lines: Vec<(String, u16)>,
    /// Lines that show, as last drawn.
    room: u16,
}

impl State {
    pub fn id(&self) -> &str {
        &self.page.id
    }

    /// Reads the page of a record. `None` when there is no such record for the owner to see.
    pub fn load(app: &App, id: &str) -> Option<Self> {
        let id = id.trim();
        if id.is_empty() || !app.snap.initialized {
            return None;
        }
        let page = match read::page(app, id) {
            Ok(page) => page?,
            Err(why) => Record {
                why: format!("Go back and open it again. {why}"),
                ..Record::new(id, "record", "The ledger could not be read just now")
            },
        };
        Some(Self {
            page: Box::new(page),
            all: false,
            chosen: 0,
            scroll: Scroll::default(),
            lines: Vec::new(),
            room: 0,
        })
    }

    fn show_all(&mut self, all: bool) {
        self.all = all;
        self.chosen = 0;
        self.scroll = Scroll::default();
    }

    fn is_seen(&self, line: u16) -> bool {
        (self.scroll.at..self.scroll.at + self.room as usize).contains(&(line as usize))
    }

    fn show(&mut self, line: u16) {
        let line = line as usize;
        let last = (line + 1).saturating_sub(self.room as usize);
        self.scroll.at = self.scroll.at.clamp(last.min(line), line);
    }

    /// Down and up walk the neighbours, and let the text pass by while none is in sight.
    fn step(&mut self, by: isize) {
        let line = |i: usize| self.lines.get(i).map(|l| l.1);
        let next = self.chosen.checked_add_signed(by);
        match (line(self.chosen), next.and_then(line)) {
            (Some(here), Some(line)) if self.is_seen(here) => {
                self.chosen = self.chosen.saturating_add_signed(by);
                self.show(line);
            }
            _ => self.scroll.by(by),
        }
    }
}

/// The page in front, while it is one.
fn top(app: &mut App) -> Option<&mut State> {
    match app.overlays.last_mut() {
        Some(Overlay::Record(s)) => Some(s),
        _ => None,
    }
}

pub(crate) fn is_reopening(app: &App, id: &str) -> bool {
    app.is_composing(|p| matches!(p, Purpose::Reopen { target } if target == id))
}

pub fn key(app: &mut App, key: KeyEvent) {
    let Some(state) = top(app) else {
        return;
    };
    let half = state.room.max(2) as isize - 1;
    match key.code {
        KeyCode::Esc | KeyCode::Backspace | KeyCode::Left if state.all => state.show_all(false),
        KeyCode::Char('m') if !state.page.sealed => state.show_all(!state.all),
        KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => state.step(1),
        KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => state.step(-1),
        KeyCode::PageDown | KeyCode::Char(' ') => state.scroll.by(half),
        KeyCode::PageUp => state.scroll.by(-half),
        KeyCode::Home => state.scroll.at = 0,
        KeyCode::End => state.scroll.at = state.scroll.max,
        KeyCode::Enter | KeyCode::Right if key.kind == KeyEventKind::Press => {
            match state.lines.get(state.chosen).cloned() {
                Some((_, line)) if !state.is_seen(line) => state.show(line),
                Some((id, _)) => app.open(&id),
                None => {}
            }
        }
        code => {
            let page = state.page.clone();
            act(app, code, *page);
        }
    }
}

fn act(app: &mut App, code: KeyCode, page: Record) {
    match code {
        KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => {
            app.overlays.pop();
        }
        KeyCode::Char('q') => app
            .overlays
            .retain(|o| !matches!(o, Overlay::Record(_) | Overlay::Palette(_))),
        KeyCode::Char('y') => {
            app.say(Tone::Plain, format!("Copied {}", page.id));
            app.copy = Some(page.id);
        }
        KeyCode::Char('d') if page.waits => app.decide_on(&page.id),
        KeyCode::Char('p') => {
            if let Some(off) = page.pinned {
                let question = page.id;
                super::palette::arm(app, Act::Pin { question, off });
            }
        }
        KeyCode::Char('o') if page.reopen => {
            super::palette::stop_typing(app);
            app.compose(Purpose::Reopen { target: page.id });
        }
        KeyCode::Char('S') => app.ask_to_stop(),
        KeyCode::Char('?') => app.overlays.push(Overlay::Help(Default::default())),
        KeyCode::Char(':') => app.overlays.push(Overlay::Palette(Default::default())),
        _ => {}
    }
}

/// The one thing that can be done with this record, beside reading it.
pub(super) fn own_key(app: &App) -> Option<(&'static str, &'static str, KeyCode)> {
    let page = app.overlays.iter().rev().find_map(|o| match o {
        Overlay::Record(s) => Some(&s.page),
        _ => None,
    })?;
    let (key, label, code) = match page.pinned {
        _ if page.waits => ("d", "decide", 'd'),
        _ if page.reopen => ("o", "try it again", 'o'),
        Some(true) => ("p", "unpin", 'p'),
        Some(false) => ("p", "put it first", 'p'),
        None => return None,
    };
    Some((key, label, KeyCode::Char(code)))
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect, state: &State) {
    let page = &state.page;
    let typing = is_reopening(app, &page.id);
    if typing {
        // A click elsewhere puts the text away. It must not leave the editor open and unseen.
        app.hit(area, Intent::Press(KeyCode::Esc));
    }
    let foot = if typing { 5 } else { 2 };
    let sheet = compose(state, inside(area), area.height >= 24);
    let mut scroll = state.scroll;
    let (view, bottom) = show(app, buf, area, &sheet, foot, &mut scroll);
    for (i, (id, y)) in sheet.links.iter().enumerate() {
        let y = (*y as usize).checked_sub(scroll.at);
        let Some(y) = y.filter(|y| *y < view.height as usize) else {
            continue;
        };
        let at = row(view, y as u16);
        if i == state.chosen || app.hovers(at) {
            lift(buf, at);
        }
        if !typing {
            app.hit(at, Intent::Open(id.clone()));
        }
    }
    if typing {
        editor(app, buf, bottom);
    } else {
        let mut keys: Vec<_> = own_key(app).into_iter().collect();
        if keys.is_empty() && !sheet.links.is_empty() {
            keys.push(("⏎", "open", KeyCode::Enter));
        }
        if !page.sealed {
            let label = if state.all { "less" } else { "more" };
            keys.push(("m", label, KeyCode::Char('m')));
        }
        keys.push(("esc", "back", KeyCode::Esc));
        buttons(app, buf, bottom, 1, &keys);
    }
    if let Some(s) = top(app) {
        s.scroll = scroll;
        s.lines = sheet.links;
        s.room = view.height;
    }
}

/// A row of keys that can also be clicked, as many as fit.
pub(super) fn buttons(
    app: &mut App,
    buf: &mut Buffer,
    area: Rect,
    at: u16,
    list: &[(&str, &str, KeyCode)],
) {
    let area = row(area, at);
    if area.is_empty() {
        return;
    }
    let mut x = 0;
    for (key, label, code) in list {
        let w = kit::hint(buf, area, x, key, label, theme::MUTE);
        if w == 0 {
            break;
        }
        app.hit(column(area, x, w - 3), Intent::Press(*code));
        x += w;
    }
}

fn editor(app: &mut App, buf: &mut Buffer, area: Rect) {
    let ask = "Why is it worth another try?";
    line(buf, area, 1, ask, ink(theme::SIGNAL));
    let room = level(area, 2, area.height.saturating_sub(3));
    if let Some((_, text)) = &app.composer {
        let hint = "The reason is kept with the record";
        kit::editor(buf, room, text, app.blink(), hint);
    }
    let keys = [
        ("⏎", "reopen it", KeyCode::Enter),
        ("esc", "keep as a draft", KeyCode::Esc),
    ];
    buttons(app, buf, area, area.height.saturating_sub(1), &keys);
}

/// A drawing as high as it needs to be, of which the window shows what fits.
pub(super) struct Sheet {
    title: String,
    note: String,
    ink: Buffer,
    height: u16,
    links: Vec<(String, u16)>,
}

impl Sheet {
    /// Room for `most` lines. Text is added with [`Sheet::text`].
    pub(super) fn new(title: &str, note: &str, w: u16, most: usize) -> Self {
        let most = most.clamp(1, 4000) as u16;
        let mut ink = Buffer::empty(Rect::new(0, 0, w.max(1), most));
        let all = ink.area;
        kit::clear(&mut ink, all, theme::BG);
        Self {
            title: capital(title),
            note: note.to_string(),
            ink,
            height: 0,
            links: Vec::new(),
        }
    }

    /// What is left below the last line.
    fn rest(&self) -> Rect {
        level(self.ink.area, self.height, self.ink.area.height)
    }

    pub(super) fn gap(&mut self) {
        self.height += 1;
    }

    /// Wrapped text `x` cells from the left, in at most `most` lines.
    pub(super) fn text(&mut self, x: u16, words: &str, style: Style, most: usize) {
        let at = column(self.rest(), x, if x == 0 { 72 } else { u16::MAX });
        let mut lines = wrap(words, at.width as usize);
        if lines.len() > most {
            let tail = lines.split_off(most - 1).join(" ");
            lines.push(cut(&tail, at.width as usize));
        }
        for (i, l) in lines.iter().enumerate() {
            line(&mut self.ink, at, i as u16, l, style);
        }
        self.height = (self.height + lines.len() as u16).min(self.ink.area.height);
    }

    /// A word on the left and what it stands for beside it, `x` cells away.
    pub(super) fn pair(&mut self, name: (&str, Style), x: u16, words: &str, most: usize) {
        let label = column(self.rest(), 0, x - 1);
        line(&mut self.ink, label, 0, name.0, name.1);
        self.text(x, words, ink(theme::INK), most);
    }
}

/// Width of the text in the window.
pub(super) fn inside(area: Rect) -> u16 {
    WIDE.min(area.width.saturating_sub(2)).saturating_sub(5)
}

/// The room for what stands in front, `h` lines high inside. It hangs from the same line whatever
/// it holds, so going from one page to the next moves nothing.
pub(super) fn front(
    app: &mut App,
    buf: &mut Buffer,
    area: Rect,
    h: u16,
    title: &str,
    note: &str,
) -> Rect {
    let air = 2 * u16::from(area.height >= 24);
    let high = (h + 2 + air).min(area.height.saturating_sub(2));
    let top = (area.height / 8).min(area.height - high - 2);
    let at = super::sheet(app, buf, level(area, top, high + 2), WIDE, high);
    let inner = pane(buf, at, title, note);
    level(inner, air / 2, inner.height - air)
}

/// Shows the part of a sheet that fits, with `foot` lines under it. Returns both rooms.
pub(super) fn show(
    app: &mut App,
    buf: &mut Buffer,
    area: Rect,
    sheet: &Sheet,
    foot: u16,
    scroll: &mut Scroll,
) -> (Rect, Rect) {
    let inner = front(
        app,
        buf,
        area,
        sheet.height + foot,
        &sheet.title,
        &sheet.note,
    );
    let view = level(inner, 0, inner.height.saturating_sub(foot));
    let height = sheet.height.min(sheet.ink.area.height);
    let from = scroll.fit(height as usize, view.height) as u16;
    for y in 0..view.height.min(height - from) {
        for x in 0..view.width.min(sheet.ink.area.width) {
            buf[(view.x + x, view.y + y)] = sheet.ink[(x, y + from)].clone();
        }
    }
    kit::scrollbar(buf, view, from as usize, height as usize);
    (view, level(inner, view.height, foot))
}

/// The whole page at width `w`: title, number, why, facts, neighbours.
fn compose(state: &State, w: u16, large: bool) -> Sheet {
    let (s, all) = (&*state.page, state.all);
    let most = |lines: usize| if all { usize::MAX } else { lines };
    let texts = s.facts.iter().chain(&s.more).map(|f| &f.1);
    let texts = texts.chain([&s.title, &s.why]);
    let lines: usize = texts.map(|t| wrap(t, 12).len()).sum();
    let mut page = Sheet::new(s.kind, &s.id, w, lines + s.links.len() + 24);

    page.text(0, &s.title, bold(theme::INK), most(3));
    page.gap();
    number(&mut page, s, large && !all);
    if s.why.is_empty() {
        page.height -= 1;
    } else {
        page.text(0, &s.why, ink(theme::MUTE), most(3));
    }

    let more = s.more.iter().filter(|_| all);
    let facts = s.facts.iter().take(most(FACTS)).chain(more);
    for (i, (name, words)) in facts.enumerate() {
        if i == 0 {
            page.gap();
        }
        page.pair((name, ink(theme::FAINT)), 14, words, most(2));
    }

    let mut listed = 0;
    for (title, links) in s.groups(all) {
        if links.is_empty() {
            continue;
        }
        page.gap();
        page.text(0, title, ink(theme::FAINT), 1);
        for link in links {
            let id = format!(" {:<5} ", link.id);
            let parts = [
                (id.as_str(), ink(theme::MUTE)),
                (&link.words, ink(theme::INK)),
            ];
            page.links.push((link.id.clone(), page.height));
            let at = page.rest();
            spans(&mut page.ink, at, 0, &parts);
            page.gap();
            listed += 1;
        }
    }
    let mut left = Vec::new();
    if s.links.len() > listed {
        left.push(format!("{} more", s.links.len() - listed));
    }
    if all && s.links.len() == read::MOST {
        left.push(format!("only the first {} are listed", read::MOST));
    }
    if s.hidden > 0 {
        left.push(format!("{} {SEALED}", s.hidden));
    }
    if !left.is_empty() {
        let words = format!(" and {}", left.join(", "));
        page.text(0, &words, ink(theme::FAINT), 2);
    }
    page
}

/// The one number of the page, with its error in words.
fn number(page: &mut Sheet, s: &Record, large: bool) {
    let (value, error, color) = match (&s.number, s.chance) {
        (Some(n), _) => {
            let color = if n.gain { theme::GAIN } else { theme::INK };
            let (value, error) = n.words();
            (value, error, color)
        }
        (None, Some(p)) => (
            format!("{:.0}%", p * 100.0),
            "chance to pass".to_string(),
            theme::INK,
        ),
        _ => return,
    };
    let at = page.rest();
    let surprise = ("✦ surprise", ink(theme::SURPRISE));
    if large {
        digits::large(&mut page.ink, 0, at.y, &value, color);
        let beside = column(at, digits::width(&value) as u16 + 3, at.width);
        if s.surprise {
            spans(&mut page.ink, beside, 1, &[surprise]);
        }
        line(&mut page.ink, beside, 2, &error, ink(theme::INK));
        page.height += 5;
    } else {
        let error = format!(", {error} ");
        let mut parts = vec![(value.as_str(), bold(color)), (&error, ink(theme::INK))];
        parts.extend(s.surprise.then_some(surprise));
        spans(&mut page.ink, at, 0, &parts);
        page.height += 2;
    }
    if let (Some(p), None) = (s.chance, &s.number) {
        let track = column(page.rest(), 0, 48);
        kit::chance(&mut page.ink, track, p, theme::INK);
        page.height += 2;
    }
}
