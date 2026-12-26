//! The strategist: what it thinks should come next, as a conversation in one column.
//!
//! Above its words stands what a program wrote from the ledger (D64). Nothing it writes gets there.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::decide::proposal_title;
use crate::actions::Act;
use crate::app::{App, Intent, Purpose, Tone, View};
use crate::data::extract_cited_ids;
use crate::kit::{
    self, bold, clear, column, hint, ink, inset, level, lift, line, row, scrollbar, spans, Scroll,
};
use crate::landscape::{epoch, Fact as Known};
use crate::text::{ago, capital, count, origin, plain, signed, width, wrap};
use crate::theme;
use crate::ui::{headline, page, travel, Hint};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Talk,
    Notebook,
    Facts,
}

#[derive(Debug, Clone, Default)]
pub struct State {
    page: Page,
    /// What the owner said since the screen opened. The ledger keeps the answers only.
    said: Vec<(String, f64)>,
    scroll: Scroll,
    /// The owner scrolled up: new lines must not move the text.
    away: bool,
    /// Every citation on the page and its line, as last drawn, and which one is chosen.
    cites: Vec<(String, usize)>,
    pick: Option<usize>,
    room: u16,
}

impl State {
    /// Shows the owner's words before the answer is there.
    pub fn said(&mut self, text: &str, at: f64) {
        self.said.push((text.to_string(), at));
        self.turn_to(Page::Talk);
    }

    fn turn_to(&mut self, page: Page) {
        self.page = page;
        self.pick = None;
        self.cites.clear();
        self.away = page != Page::Talk;
        self.scroll = Scroll::default();
    }

    fn flip(&mut self, page: Page) {
        self.turn_to(if self.page == page { Page::Talk } else { page });
    }

    fn scroll(&mut self, by: isize) {
        self.scroll.by(by);
        self.away = self.page != Page::Talk || self.scroll.at < self.scroll.max;
    }

    /// Chooses a citation and brings its line into sight.
    fn choose(&mut self, i: usize) {
        let Some(&(_, at)) = self.cites.get(i) else {
            return;
        };
        self.pick = Some(i);
        let low = (at + 1).saturating_sub(self.room as usize);
        self.scroll.at = self.scroll.at.clamp(low.min(at), at);
        self.scroll(0);
    }

    /// The next citation, or the first one in sight.
    fn step(&mut self, by: isize) {
        let last = self.cites.len().saturating_sub(1);
        let top = self.scroll.at;
        let next = match self.pick {
            Some(i) => i.saturating_add_signed(by).min(last),
            None if by > 0 => self.cites.iter().position(|c| c.1 >= top).unwrap_or(last),
            None => last,
        };
        self.choose(next);
    }
}

pub fn hints(app: &App) -> Vec<Hint> {
    let s = &app.strategist;
    if app.snap.goal.is_none() {
        vec![]
    } else if s.pick.is_some() {
        vec![("⏎", "open"), ("←→", "next source"), ("esc", "back")]
    } else if s.page == Page::Facts {
        vec![("esc", "back"), ("↑↓", "read")]
    } else if s.page == Page::Notebook {
        vec![("esc", "back"), ("↑↓", "read"), ("←→", "sources")]
    } else if !app.snap.strategist.enabled {
        vec![("⏎", "turn it on"), ("←→", "sources"), ("n", "notebook")]
    } else if app.demo {
        vec![("i", "talk"), ("←→", "sources"), ("n", "notebook")]
    } else {
        vec![("←→", "sources"), ("n", "notebook"), ("f", "all the facts")]
    }
}

pub fn focused(app: &App) -> Option<String> {
    let s = &app.strategist;
    Some(s.cites.get(s.pick?)?.0.clone())
}

/// A click on the citation with this number. Again, and it opens.
pub fn select(app: &mut App, number: &str) {
    match number.parse() {
        Ok(i) if app.strategist.pick == Some(i) => open(app),
        Ok(i) => app.strategist.choose(i),
        Err(_) => {}
    }
}

/// A question that waits is decided, everything else is read.
fn open(app: &mut App) {
    let Some(id) = focused(app) else { return };
    let waits = staged(app).contains(&id);
    let to = if waits { Intent::Decide } else { Intent::Open };
    app.follow(to(id));
}

/// The proposals that wait for the owner.
fn staged(app: &App) -> Vec<String> {
    let waits = app.snap.proposals.iter().filter(|p| p.state == "staged");
    waits.map(|p| p.id.clone()).collect()
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    let s = &mut app.strategist;
    let page = s.room.max(2) as isize - 1;
    if let Some(by) = travel(key.code, page) {
        s.scroll(by);
        return true;
    }
    match key.code {
        KeyCode::Right | KeyCode::Char('l') => s.step(1),
        KeyCode::Left | KeyCode::Char('h') => s.step(-1),
        KeyCode::Char('n') => s.flip(Page::Notebook),
        KeyCode::Char('f') => s.flip(Page::Facts),
        KeyCode::Enter if s.pick.is_some() => open(app),
        KeyCode::Enter => match app.snap.goal.as_ref().map(|g| g.id.clone()) {
            Some(goal) if !app.snap.strategist.enabled => {
                app.arm(Act::StrategistOn { goal, on: true });
            }
            _ => talk(app),
        },
        KeyCode::Char('i') => talk(app),
        KeyCode::Char('d') => match staged(app).first() {
            Some(id) => app.decide_on(id),
            None => app.go(View::Decide),
        },
        KeyCode::Esc if s.pick.is_some() => s.pick = None,
        KeyCode::Esc if s.page != Page::Talk || s.away => s.turn_to(Page::Talk),
        _ => return false,
    }
    true
}

fn talk(app: &mut App) {
    let why = if app.snap.goal.is_none() {
        "There is no goal yet, so there is no strategist to talk to"
    } else if !app.snap.strategist.enabled {
        "The strategist is off. Enter turns it on"
    } else if is_thinking(app) {
        "It is still answering your last message"
    } else {
        app.strategist.turn_to(Page::Talk);
        if app.demo {
            return app.compose(Purpose::Talk);
        }
        // `hx talk` refuses every goal without a stand-in, and leaves a trace of it each time.
        "No live talk yet, only in the demo"
    };
    app.say(Tone::Plain, why);
}

fn is_thinking(app: &App) -> bool {
    matches!(app.busy, Some((Act::Talk { .. }, _)))
}

/// How much a fact matters, most first. The last kind shows only once unfolded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Stopped,
    Doubtful,
    Main,
    More,
}
use Rank::{Doubtful, Main, More, Stopped};

/// A goal that nobody can judge yet, and nothing was.
fn is_unmeasurable(app: &App) -> bool {
    let goal = app.snap.goal.as_ref();
    app.snap.landscape.noise.is_none()
        && goal.is_some_and(|g| g.state == "draft" && g.judge.as_deref() != Some("locked"))
}

/// What the program holds true, in words.
fn facts(app: &App) -> Vec<(Rank, String)> {
    let s = &app.snap.strategist;
    let Some(h) = &s.header else {
        return Vec::new();
    };
    let version = match (&h.confirmed_base, h.base_owner_confirmed) {
        (Some(b), true) => format!("version {b} is confirmed by you"),
        (Some(b), false) => format!("version {b} is not confirmed by you"),
        (None, _) => "no version is confirmed yet".to_string(),
    };
    let pieces = match h.provisional_pieces {
        0 => "no piece waits to be confirmed".to_string(),
        1 => "1 piece is not yet confirmed".to_string(),
        n => format!("{n} pieces are not yet confirmed"),
    };
    let measuring = if h.judge_frozen {
        let why = h.freeze_reason.as_deref();
        let why = plain(why.unwrap_or("it drifts"));
        (Stopped, format!("measuring is paused: {why}"))
    } else if is_unmeasurable(app) {
        (
            Doubtful,
            "nothing can be measured before there is a judge".to_string(),
        )
    } else {
        (Main, "measuring is open".to_string())
    };
    let points = h.relation_points.map_or(String::new(), |n| {
        format!(" on {}", count(n as usize, "point"))
    });
    let (rank, how) = match h.relation_state.as_str() {
        "proven" => (Main, "proven to follow"),
        "stale" => (Doubtful, "no longer proven to follow"),
        "none" => (Doubtful, "not yet compared with"),
        _ => (Doubtful, "not proven to follow"),
    };
    let relation = match h.relation_state.as_str() {
        "none" if !app.snap.landscape.has_hills() => {
            "there is no official result to compare with".to_string()
        }
        _ => format!("local results are {how} the official ones{points}"),
    };
    let check = match (&h.judge_id, h.audit_uses_max) {
        (None, _) if h.audit_uses == 0 => "there is no judge yet".to_string(),
        (_, Some(max)) => format!("uses of the hidden check: {} of {max}", h.audit_uses),
        (_, None) => format!("uses of the hidden check: {}", h.audit_uses),
    };
    let share = format!(
        "the strategist used {:.1} % of this goal's quota, and may use {:.1} %",
        h.strategist_share_used * 100.0,
        h.strategist_share_limit * 100.0
    );
    let lane = match &s.free_lane {
        Some(id) => format!("the free lane is {id}, and the strategist cannot touch it"),
        None => "no free lane is at work".to_string(),
    };
    let mut list = vec![(Main, version), (Main, pieces), measuring, (rank, relation)];
    list.extend([check, share, lane].map(|words| (More, words)));
    list.sort_by_key(|f| f.0.min(Main));
    list
}

/// `text` on at most `most` lines. What does not fit goes on the last one, which is cut when drawn.
fn fold(text: &str, width: u16, most: u16) -> Vec<String> {
    let mut lines = wrap(text, width as usize);
    let most = most.max(1) as usize;
    if lines.len() > most {
        let rest = lines.split_off(most - 1).join(" ");
        lines.push(rest);
    }
    lines
}

/// The facts on top, folded: what is out of order in full, then the rest. Returns the room below.
fn header(app: &mut App, buf: &mut Buffer, area: Rect) -> Rect {
    if app.strategist.page == Page::Facts {
        line(buf, area, 0, "The program says", ink(theme::FAINT));
        return level(area, 1, area.height);
    }
    let list = facts(app);
    let mut y = 0;
    let mut by = "The program says: ";
    for (is_wrong, most) in [(true, area.height / 2), (false, area.height / 4)] {
        let shown = list.iter().filter(|f| f.0 < More);
        let part = shown.filter(|f| (f.0 < Main) == is_wrong);
        let part: Vec<&str> = part.map(|f| f.1.as_str()).collect();
        if part.is_empty() {
            continue;
        }
        let words = capital(&format!("{by}{}.", part.join(", ")));
        let color = match list[0].0 {
            _ if !is_wrong => theme::FAINT,
            Stopped => theme::STOP,
            _ => theme::INK,
        };
        for text in fold(&words, area.width, most) {
            y += line(buf, level(area, y, 1), 0, &text, ink(color)).min(1);
        }
        by = "";
    }
    app.hit(level(area, 0, y), Intent::Press(KeyCode::Char('f')));
    level(area, y + u16::from(area.height > 12), area.height)
}

/// What the ledger holds under an id, in words, and the number in them when it is a real gain.
fn source(app: &App, id: &str) -> (String, Option<String>) {
    let snap = &app.snap;
    let plainly = |words: String| (words, None);
    if let Some(p) = snap.proposals.iter().find(|p| p.id == id) {
        let is_staged = p.state == "staged";
        let state = if is_staged {
            "waits for your word"
        } else {
            &p.state
        };
        return plainly(format!("{state}: {}", proposal_title(snap, p)));
    }
    if let Some(b) = snap.bases.iter().find(|b| b.id == id) {
        let what = format!("a version of {}", count(b.pieces, "piece"));
        return plainly(what);
    }
    if let Some(leg) = snap.leg(id) {
        return match leg.verdicts.first() {
            _ if leg.sealed => plainly(kit::SEALED.to_string()),
            _ if leg.is_live() => plainly(format!("at work: {}", leg.statement)),
            Some(v) => source(app, &v.id),
            None => plainly(format!("ended without a verdict: {}", leg.statement)),
        };
    }
    let Some(item) = snap.feed.iter().find(|f| f.record_id == id) else {
        let asked = snap.landscape.records.iter().find(|r| r.id == id);
        return plainly(match asked.map(|r| &r.fact) {
            Some(Known::Asked { statement, .. }) => format!("a question: {statement}"),
            _ => "Enter looks it up".to_string(),
        });
    };
    let said = |key: &str| item.details[key].as_str().unwrap_or_default();
    let number = |key: &str| item.details[key].as_f64().map(signed).unwrap_or_default();
    let from = origin(said("origin"));
    let on = match said("pool") {
        "" => String::new(),
        pool => format!(" on {}", plain(pool)),
    };
    let word = kit::outcome(said("outcome"));
    match (item.kind.as_str(), said("outcome")) {
        ("verdict", outcome @ ("accepted" | "worse")) => {
            let mean = number("mean");
            let words = format!("{word} of {mean}{on}, {from}");
            (words, (outcome == "accepted").then_some(mean))
        }
        ("verdict", _) => plainly(format!("{word}{on}, {from}")),
        ("price", _) => {
            let is_old = item.details["stale"] == 1;
            let old = if is_old { ", on an older version" } else { "" };
            let value = number("value");
            plainly(format!("at most {value} to win{on}, {from}{old}"))
        }
        ("closure", _) => plainly(format!("a dead end{on}, {from}: {}", said("killed_by"))),
        _ => plainly(format!("{}, {from}", item.summary)),
    }
}

/// What the chosen citation stands for. The place for it is always kept.
fn chosen(app: &mut App, buf: &mut Buffer, area: Rect) {
    let Some(id) = focused(app) else { return };
    let (words, gain) = source(app, &id);
    let gain = gain.unwrap_or_default();
    let said = fold(&format!("{id}, {words}"), area.width, area.height);
    for (y, text) in said.iter().enumerate() {
        let (before, won, after) = match text.split_once(&gain) {
            Some((before, after)) if !gain.is_empty() => (before, gain.as_str(), after),
            _ => (text.as_str(), "", ""),
        };
        let (mute, green) = (ink(theme::MUTE), ink(theme::GAIN));
        spans(
            buf,
            area,
            y as u16,
            &[(before, mute), (won, green), (after, mute)],
        );
    }
    app.hit(area, Intent::Press(KeyCode::Enter));
}

struct Row {
    text: String,
    style: Style,
    /// Bytes of the text that cite, and the number of the citation.
    marks: Vec<(std::ops::Range<usize>, usize)>,
}

/// The lines of the page, and the citations in them.
#[derive(Default)]
struct Text {
    rows: Vec<Row>,
    cites: Vec<(String, usize)>,
    width: u16,
}

impl Text {
    fn push(&mut self, text: String, style: Style, ids: &[String]) {
        let mut marks = Vec::new();
        for (range, id) in words(&text) {
            if ids.iter().any(|i| i == id) {
                marks.push((range, self.cites.len()));
                self.cites.push((id.to_string(), self.rows.len()));
            }
        }
        self.rows.push(Row { text, style, marks });
    }

    fn turn(&mut self, label: &str, text: &str, color: Color) {
        if !self.rows.is_empty() {
            self.push(String::new(), Style::new(), &[]);
        }
        self.push(label.to_string(), ink(theme::FAINT), &[]);
        self.say(text, color);
    }

    /// Words stand further in than labels, so none of them can pass for one.
    fn say(&mut self, text: &str, color: Color) {
        let ids = extract_cited_ids(text);
        let mut is_entry = false;
        for par in text.trim().lines() {
            let (style, par) = match par.trim_start_matches('#') {
                head if head.len() < par.len() => (bold(color), head.trim_start()),
                _ => (ink(color), par),
            };
            // The lines of an entry hang under its first word.
            let was_entry = is_entry;
            is_entry = par.starts_with("- ") || par.starts_with("* ");
            if was_entry && !is_entry && !par.is_empty() {
                self.push(String::new(), style, &[]);
            }
            let mut start = if is_entry { "  - " } else { "  " };
            let room = (self.width as usize).saturating_sub(start.len());
            for l in wrap(&par[start.len() - 2..], room) {
                self.push(format!("{start}{l}"), style, &ids);
                start = &"    "[..start.len()];
            }
        }
    }
}

/// The words of a line and where they stand.
fn words(text: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str)> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let at = w.as_ptr() as usize - text.as_ptr() as usize;
            (at..at + w.len(), w)
        })
}

fn text(app: &App, width: u16) -> Text {
    let s = &app.snap.strategist;
    let mut out = Text {
        width,
        ..Text::default()
    };
    match app.strategist.page {
        Page::Facts => {
            let words = facts(app).into_iter().map(|f| capital(&f.1) + ".\n");
            out.say(&words.collect::<String>(), theme::INK);
        }
        Page::Notebook => {
            let none = "It is empty until the strategist wakes for the first time.";
            let text = s.notebook.as_deref().unwrap_or(none);
            out.turn("Its notebook", text, theme::INK);
        }
        Page::Talk => {
            let own = &app.strategist.said;
            let own = own.iter().map(|(t, at)| (Some(*at), "You", t, theme::MUTE));
            let its = s.messages.iter();
            let its = its.map(|m| (epoch(&m.at), "Strategist", &m.text, theme::INK));
            let mut all: Vec<_> = its.chain(own).collect();
            all.sort_by(|a, b| a.0.unwrap_or(0.0).total_cmp(&b.0.unwrap_or(0.0)));
            for (at, who, text, color) in all {
                let when = at.map_or(String::new(), |t| format!(", {}", ago(app.now() - t)));
                out.turn(&format!("{who}{when}"), text, color);
            }
            if out.rows.is_empty() {
                out.say(
                    "Nothing said yet. Its digests and answers will stand here.",
                    theme::FAINT,
                );
            }
        }
    }
    out
}

/// Lets go of the owner's words when they were never sent: then they are back in the editor.
fn settle(app: &mut App) {
    let last = app.strategist.said.last().map(|s| s.0.as_str());
    let draft = app.draft(&Purpose::Talk).map(|c| c.text().trim());
    if last.is_some() && last == draft && !is_thinking(app) {
        app.strategist.said.pop();
    }
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    settle(app);
    let area = page(area);
    if app.snap.goal.is_none() {
        let none = "No goal yet, so no strategist. hx goal new sets one.";
        headline(buf, area, none);
        return;
    }
    let waiting = staged(app).len();
    let answer = match (app.snap.strategist.enabled, waiting) {
        (false, _) => "Your strategist is off. Enter turns it on.".to_string(),
        (_, 0) => "Your strategist proposes nothing now.".to_string(),
        (_, 1) => "1 proposal waits for your word.".to_string(),
        (_, n) => format!("{n} proposals wait for your word."),
    };
    let below = headline(buf, area, &answer);
    if app.snap.strategist.enabled && waiting > 0 {
        let top = row(area, 0);
        let beside = column(top, width(&answer) as u16 + 3, top.width);
        hint(buf, beside, 0, "d", "decide", theme::SIGNAL);
        app.hit(top, Intent::Press(KeyCode::Char('d')));
    }
    let area = header(app, buf, below);
    let box_h = box_height(app, area);
    let gap = if area.width < 66 { 2 } else { 3 };
    let text = text(app, area.width);
    let total = text.rows.len();
    let room = area.height.saturating_sub(box_h + gap);
    let s = &mut app.strategist;
    s.room = room;
    s.cites = text.cites;
    s.pick = s.pick.filter(|i| *i < s.cites.len());
    s.scroll.fit(total, room);
    if !s.away {
        s.scroll.at = s.scroll.max;
    }
    let (top, pick) = (s.scroll.at, s.pick);
    let view = level(area, 0, room.min(total as u16));
    for (y, line) in text.rows.iter().skip(top).take(room as usize).enumerate() {
        draw_row(app, buf, row(view, y as u16), line, pick);
    }
    scrollbar(buf, view, top, total);
    chosen(app, buf, level(area, view.height + gap - 2, 2));
    write_here(app, buf, level(area, view.height + gap, box_h));
}

fn draw_row(app: &mut App, buf: &mut Buffer, area: Rect, row: &Row, pick: Option<usize>) {
    line(buf, area, 0, &row.text, row.style);
    for (range, number) in &row.marks {
        let x = width(&row.text[..range.start]) as u16;
        let at = column(area, x, range.len() as u16);
        if pick == Some(*number) {
            line(buf, at, 0, &row.text[range.clone()], bold(theme::INK));
            lift(buf, column(area, x.saturating_sub(1), at.width + 2));
        } else if app.hovers(at) {
            lift(buf, at);
        }
        app.hit(at, Intent::Select(number.to_string()));
    }
}

/// There is a box only where something can be written.
fn box_height(app: &App, area: Rect) -> u16 {
    if app.strategist.page != Page::Talk || !app.snap.strategist.enabled || !app.demo {
        return 0;
    }
    let lines = match &app.composer {
        Some((Purpose::Talk, c)) => c.layout(area.width.saturating_sub(4) as usize).0.len(),
        _ => 1,
    };
    let air = if area.height < 14 { 0 } else { 2 };
    (lines as u16).min(area.height / 2).max(1) + air
}

fn write_here(app: &mut App, buf: &mut Buffer, area: Rect) {
    if area.is_empty() {
        return;
    }
    clear(buf, area, theme::LIFT);
    let pad = u16::from(area.height > 2);
    let text = level(inset(area, 2), pad, area.height - 2 * pad);
    if let Some((Purpose::Talk, composer)) = &app.composer {
        return kit::editor(buf, text, composer, app.blink(), "Ask it anything");
    }
    if is_thinking(app) {
        line(buf, text, 0, "Thinking", ink(theme::MUTE));
        return;
    }
    let words = match app.draft(&Purpose::Talk) {
        Some(_) => "go on with your draft",
        None => "write to it (a demo stand-in)",
    };
    hint(buf, text, 0, "i", words, theme::MUTE);
    app.hit(area, Intent::Press(KeyCode::Char('i')));
}
