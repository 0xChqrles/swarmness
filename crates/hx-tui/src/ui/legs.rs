//! Legs: who is working right now, and on what. The finished ones stand folded behind one row, and
//! Enter opens the page of a leg in the same place: its work, its brief, its debrief.
//! Nothing of a sealed leg is shown but its family.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::actions::Act;
use crate::app::{App, Intent, Overlay, Purpose, Tone, View};
use crate::data::{load_leg_detail, Leg, LegDetail, LegVerdict};
use crate::kit::{
    bold, column, editor, hairline, ink, level, line, row, scrollbar, short_outcome, Cursor,
    Scroll, SEALED,
};
use crate::landscape::epoch;
use crate::text::{ago, capital, cut, plain, span, width, worth, wrap};
use crate::theme;
use crate::ui::{held_up, travel, Entry, Hint, Item};

/// `hx leg debrief` refuses every leg without a stand-in.
const NO_LIVE_DEBRIEF: &str = "No live debrief in this version of hx: only the demo answers";
/// Id of the row that folds the finished legs.
const FINISHED: &str = "finished";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Work,
    Brief,
    Debrief,
}

impl Section {
    pub const ALL: [Self; 3] = [Self::Work, Self::Brief, Self::Debrief];

    pub fn label(self) -> &'static str {
        ["Work", "Brief", "Debrief"][self as usize]
    }
}

#[derive(Debug, Clone, Default)]
pub struct State {
    /// What was read for the open leg, or why it could not be.
    pub detail: Option<(String, Result<LegDetail, String>)>,
    pub talk_scroll_to_end: bool,
    pub section: Section,
    /// The leg whose page is open.
    open: Option<String>,
    /// What was in front when it was opened from elsewhere.
    pub(crate) back: Option<(View, Vec<Overlay>)>,
    /// The finished legs are listed too.
    unfolded: bool,
    cursor: Cursor,
    scroll: Scroll,
    /// Lines of the list or of the text that fit.
    room: usize,
}

impl State {
    fn turn_to(&mut self, section: Section) {
        self.section = section;
        self.scroll = Scroll::default();
        self.talk_scroll_to_end = section == Section::Debrief;
    }
}

/// The leg whose page is open.
fn opened(app: &App) -> Option<&Leg> {
    app.snap.leg(app.legs.open.as_deref()?)
}

/// The rows of the list: the legs at work, the longest first, then the fold, which is `None`.
fn rows(app: &App) -> Vec<Option<&Leg>> {
    let (live, done): (Vec<&Leg>, Vec<&Leg>) = app.snap.legs.iter().partition(|l| l.is_live());
    let mut rows: Vec<_> = live.into_iter().rev().map(Some).collect();
    if !done.is_empty() {
        rows.push(None);
        if app.legs.unfolded {
            rows.extend(done.into_iter().map(Some));
        }
    }
    rows
}

fn row_id<'a>(row: &Option<&'a Leg>) -> &'a str {
    row.map_or(FINISHED, |l| &l.id)
}

pub fn select(app: &mut App, id: &str) {
    if let Some(section) = Section::ALL.into_iter().find(|s| s.label() == id) {
        app.legs.turn_to(section);
        return;
    }
    let again = app.legs.cursor.id() == Some(id);
    let listed = app.legs.open.is_none() && rows(app).iter().any(|r| row_id(r) == id);
    if id == FINISHED && again {
        app.legs.unfolded = !app.legs.unfolded;
    } else if listed && !again {
        app.legs.cursor.select(id);
    } else {
        show(app, id);
    }
}

/// Opens the page of a leg.
pub fn show(app: &mut App, id: &str) {
    if app.snap.leg(id).is_none() {
        app.say(Tone::Plain, format!("There is no leg {id} to show"));
        return;
    }
    app.legs.open = Some(id.to_string());
    app.legs.back = None;
    app.legs.turn_to(Section::Work);
}

/// The same from another screen or from a page: Esc returns there.
pub fn show_from(app: &mut App, id: &str) {
    let from = (app.view, std::mem::take(&mut app.overlays));
    app.put_text_away();
    app.go(View::Legs);
    show(app, id);
    // From the list itself, Esc goes back to the list.
    app.legs.back = (from.0 != View::Legs || !from.1.is_empty()).then_some(from);
}

/// Back to where it was opened from, or to the list with the leg in sight.
fn close(app: &mut App) {
    if let Some((view, overlays)) = app.legs.back.take() {
        app.legs.open = None;
        app.go(view);
        app.overlays = overlays;
        return;
    }
    if let Some(leg) = opened(app).cloned() {
        app.legs.unfolded |= !leg.is_live();
        app.legs.cursor.select(leg.id);
    }
    app.legs.open = None;
}

pub fn focused(app: &App) -> Option<String> {
    let id = app.legs.open.as_deref().or(app.legs.cursor.id())?;
    app.snap.leg(id).map(|l| l.id.clone())
}

// --------------------------------------------------------------------- keys

pub fn hints(app: &App) -> Vec<Hint> {
    let Some(leg) = opened(app) else {
        let does = match app.legs.cursor.id() {
            None => return vec![],
            Some(FINISHED) if app.legs.unfolded => "hide them",
            Some(FINISHED) => "show them",
            Some(_) => "open",
        };
        return vec![("↑↓", "choose"), ("⏎", does)];
    };
    if leg.sealed {
        return vec![("esc", "back")];
    }
    let third = match pin_act(app, leg) {
        _ if app.legs.section == Section::Debrief && answers(app, leg) => ("i", "write"),
        Some(Act::Pin { off: true, .. }) => ("p", "unpin"),
        Some(_) => ("p", "pin"),
        None => ("⏎", "its result"),
    };
    vec![("esc", "back"), ("←→", "parts"), third]
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    let page = app.legs.room.max(2) as isize - 1;
    let by = travel(key.code, page).unwrap_or(0);
    let Some(leg) = opened(app).cloned() else {
        return list_key(app, key.code, by);
    };
    let part = app.legs.section as usize;
    match key.code {
        _ if by != 0 => app.legs.scroll.by(by),
        KeyCode::Esc => close(app),
        KeyCode::Enter => {
            // The record the leg was for: what the judge found, or else what was asked.
            let found = leg.verdicts.first().map(|v| v.id.clone());
            match found.or(leg.question.clone()).filter(|_| !leg.sealed) {
                Some(id) => app.open(&id),
                None => app.say(Tone::Plain, "It has no result to show"),
            }
        }
        KeyCode::Char('i' | 'p') if leg.sealed => app.say(Tone::Plain, capital(SEALED)),
        KeyCode::Right | KeyCode::Char('l') if part < 2 => {
            app.legs.turn_to(Section::ALL[part + 1]);
        }
        KeyCode::Left | KeyCode::Char('h') if part > 0 => {
            app.legs.turn_to(Section::ALL[part - 1]);
        }
        KeyCode::Char('i') => {
            // When it cannot answer, its page says why.
            app.legs.turn_to(Section::Debrief);
            if answers(app, &leg) {
                app.compose(debrief(&leg));
            }
        }
        KeyCode::Char('p') => match pin_act(app, &leg) {
            Some(act) => app.arm(act),
            None => app.say(Tone::Plain, "Only an open question can be put first"),
        },
        _ => return false,
    }
    true
}

fn list_key(app: &mut App, code: KeyCode, by: isize) -> bool {
    let mut cursor = std::mem::take(&mut app.legs.cursor);
    let ids: Vec<&str> = rows(app).iter().map(row_id).collect();
    cursor.step(&ids, by);
    let chosen = cursor.id().map(str::to_string);
    app.legs.cursor = cursor;
    if let Some(id) = chosen.filter(|_| code == KeyCode::Enter) {
        select(app, &id);
        return true;
    }
    by != 0
}

fn answers(app: &App, leg: &Leg) -> bool {
    app.demo && leg.can_debrief()
}

fn debrief(leg: &Leg) -> Purpose {
    let leg = leg.id.clone();
    Purpose::Debrief { leg }
}

/// Puts the question of the leg first, or lets it go. `None` when that would change nothing.
fn pin_act(app: &App, leg: &Leg) -> Option<Act> {
    let (id, read) = app.legs.detail.as_ref()?;
    let detail = read.as_ref().ok().filter(|_| *id == leg.id)?;
    let open = detail.question_state.as_deref()? != "closed";
    let question = leg.question.clone().filter(|_| open)?;
    Some(Act::Pin {
        question,
        off: detail.pinned,
    })
}

// -------------------------------------------------------------------- words

fn question(leg: &Leg) -> String {
    match &leg.pool {
        _ if leg.sealed => format!("Work by {}", leg.family),
        _ if !leg.statement.is_empty() => leg.statement.clone(),
        Some(pool) => capital(&plain(pool)),
        None => "No question on record".to_string(),
    }
}

fn driven(app: &App) -> bool {
    let status = app.snap.status.as_ref();
    status.is_some_and(|s| s.controls.supervisor_running)
}

/// Who is on it and for how long, or who was.
pub(super) fn who(app: &App, leg: &Leg) -> String {
    let now = app.now();
    let from = epoch(&leg.started_at).unwrap_or(now);
    let words = match (leg.state.as_str(), leg.ended_at.as_deref().and_then(epoch)) {
        ("waiting", _) => "waiting".to_string(),
        ("starting" | "running", _) if !driven(app) => "left at work".to_string(),
        ("starting", _) => "starting".to_string(),
        ("running", _) => format!("for {}", span(now - from)),
        (state, end) => {
            let word = if state == "lost" { "lost" } else { "ended" };
            end.map_or(word.to_string(), |to| {
                format!("for {}, {word} {}", span(to - from), ago(now - to))
            })
        }
    };
    format!("{}, {words}", leg.family)
}

/// What the judge found, in a word or a number.
fn result(v: &LegVerdict) -> String {
    match v.outcome.as_str() {
        "accepted" => worth(&v.origin, v.mean, v.unit.as_deref()),
        "worse" => "a loss".to_string(),
        "rider" => "not measurable here".to_string(),
        other => short_outcome(other),
    }
}

/// Its work was to say how to measure the goal, so no judge ever rules on it.
fn designs(app: &App, leg: &Leg) -> bool {
    let mut asked = app.snap.goal.iter().flat_map(|g| &g.questions);
    asked.any(|q| q.kind == "measure-design" && leg.question.as_deref() == Some(&q.id))
}

/// Why a leg left nothing.
fn trouble(leg: &Leg) -> &'static str {
    match leg.end_class.as_deref().unwrap_or("") {
        "QUOTA" => "Its plan ran out.",
        "CONTEXT" => "The work became too long for it.",
        "REFUSED" => "The model declined the work.",
        "HUNG" => "It stopped answering.",
        "ERROR" | "CRASHED" => "It ended on an error.",
        "TAMPER" => "It was ended for touching what it may not change.",
        _ => "It left no report.",
    }
}

/// Who is at work, and what keeps others from joining.
fn sentence(app: &App) -> String {
    let n = app.snap.working();
    let is = |n: usize, word| match n {
        0 => format!("no {word} is"),
        1 => format!("1 {word} is"),
        n => format!("{n} {word}s are"),
    };
    match held_up(app) {
        Some(why) if n > 0 => format!("{why}. {} still at work.", is(n, "leg")),
        Some(why) => {
            let (first, rest) = why.split_at(1);
            format!("Nothing is at work: {}{rest}.", first.to_lowercase())
        }
        None => {
            let places = app.snap.fleet.max_total_legs as usize;
            let free = is(places.saturating_sub(n), "place");
            format!("{} at work, {free} free.", capital(&is(n, "leg")))
        }
    }
}

// ------------------------------------------------------------------ drawing

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let area = super::page(area);
    if let Some(leg) = opened(app).cloned() {
        return page(app, buf, area, &leg);
    }
    app.legs.open = None;
    let room = super::headline(buf, area, &sentence(app));
    app.legs.room = room.height as usize;
    if app.snap.legs.is_empty() {
        let words = "A leg is one work session of one agent. The first will stand here.";
        crate::kit::paragraph(buf, room, 0, 0, words, ink(theme::FAINT));
        return;
    }
    let rows = rows(app).into_iter();
    let entries: Vec<Entry> = rows.map(|r| Entry::Item(item(app, r))).collect();
    let mut cursor = std::mem::take(&mut app.legs.cursor);
    super::list(app, buf, room, &entries, &mut cursor);
    app.legs.cursor = cursor;
}

fn item(app: &App, leg: Option<&Leg>) -> Item {
    let Some(leg) = leg else {
        let done = app.snap.legs.len() - app.snap.live_legs();
        return Item {
            id: FINISHED.to_string(),
            title: format!("{done} finished"),
            ..Item::default()
        };
    };
    let ruled = leg.verdicts.first();
    let value = match ruled {
        _ if leg.sealed => "sealed".to_string(),
        _ if leg.is_live() => who(app, leg),
        Some(v) => result(v),
        None if leg.state == "lost" => "lost".to_string(),
        None if designs(app, leg) => "wrote a plan".to_string(),
        None => "not measured".to_string(),
    };
    let gain = !leg.is_live() && ruled.is_some_and(|v| v.outcome == "accepted");
    Item {
        id: leg.id.clone(),
        title: question(leg),
        value,
        tone: gain.then_some(theme::GAIN),
        ..Item::default()
    }
}

fn page(app: &mut App, buf: &mut Buffer, area: Rect, leg: &Leg) {
    if leg.sealed {
        let room = super::headline(buf, area, &capital(SEALED));
        line(buf, room, 0, &question(leg), ink(theme::MUTE));
        return;
    }
    if app.legs.detail.as_ref().is_none_or(|(id, _)| *id != leg.id) {
        app.legs.detail = Some((leg.id.clone(), load_leg_detail(&app.home, &leg.id)));
    }
    let w = area.width as usize;
    let question = question(leg);
    // The headline has two lines. Its record has the whole of a longer question.
    let title = match &wrap(&question, w)[..] {
        [a, b, c, ..] => format!("{a}\n{}", cut(&format!("{b} {c}"), w)),
        _ => question,
    };
    let air = u16::from(area.height > 12);
    let used = super::headline(buf, area, &title).y - area.y - air;
    line(buf, area, used, &who(app, leg), ink(theme::MUTE));
    tabs(app, buf, row(area, used + 1 + air));
    let mut body = level(area, used + 2 + 2 * air, area.height);
    if app.legs.section == Section::Debrief {
        body.height -= ask(app, buf, body, leg);
    }

    let mut text = Text {
        width: w,
        lines: Vec::new(),
    };
    match &app.legs.detail {
        Some((_, Ok(detail))) => match app.legs.section {
            Section::Work => work(&mut text, leg, detail),
            Section::Brief => brief(&mut text, detail),
            Section::Debrief => talk(&mut text, app, leg, detail),
        },
        Some((_, Err(why))) => {
            let words = format!("This leg could not be read: {why}. r reads it again.");
            text.add(&words, ink(theme::MUTE));
        }
        None => {}
    }
    scrolled(app, buf, body, &text.lines);
}

fn tabs(app: &mut App, buf: &mut Buffer, at: Rect) {
    let mut x = 0;
    for section in Section::ALL {
        let cell = column(at, x, width(section.label()) as u16);
        let style = if section == app.legs.section {
            bold(theme::INK).add_modifier(Modifier::UNDERLINED)
        } else {
            ink(theme::FAINT)
        };
        line(buf, cell, 0, section.label(), style);
        app.hit(cell, Intent::Select(section.label().to_string()));
        x += cell.width + 3;
    }
}

fn scrolled(app: &mut App, buf: &mut Buffer, at: Rect, lines: &[Line<'_>]) {
    let st = &mut app.legs;
    st.room = at.height as usize;
    st.scroll.fit(lines.len(), at.height);
    if std::mem::take(&mut st.talk_scroll_to_end) {
        st.scroll.at = st.scroll.max;
    }
    let offset = st.scroll.at;
    for (y, line) in lines.iter().skip(offset).take(st.room).enumerate() {
        buf.set_line(at.x, at.y + y as u16, line, at.width);
    }
    scrollbar(buf, at, offset, lines.len());
}

/// Where to write to a leg that can answer. Returns the lines it took.
fn ask(app: &mut App, buf: &mut Buffer, body: Rect, leg: &Leg) -> u16 {
    if !answers(app, leg) {
        return 0;
    }
    let purpose = debrief(leg);
    let writing = app.is_composing(|p| *p == purpose);
    let kept = app.composer.as_ref().filter(|_| writing).map(|(_, c)| c);
    let text = kept.or(app.draft(&purpose)).cloned().unwrap_or_default();
    let lines = text.layout(body.width as usize).0.len() as u16;
    let high = (lines + 1).min((body.height / 2).max(2));
    let at = level(body, body.height.saturating_sub(high), high);
    hairline(buf, at);
    let (field, lit) = (level(at, 1, high), writing && app.blink());
    editor(buf, field, &text, lit, "Ask it anything");
    if !writing {
        app.hit(at, Intent::Press(KeyCode::Char('i')));
    }
    at.height
}

// -------------------------------------------------------------------- parts

struct Text {
    width: usize,
    lines: Vec<Line<'static>>,
}

impl Text {
    fn add(&mut self, words: &str, style: Style) {
        let lines = wrap(words, self.width).into_iter();
        self.lines.extend(lines.map(|l| Line::styled(l, style)));
    }

    /// Words under a faint label, with air above. Nothing when there are no words.
    fn part(&mut self, label: impl Into<Line<'static>>, words: &str, style: Style) {
        if words.trim().is_empty() {
            return;
        }
        if !self.lines.is_empty() {
            self.lines.push(Line::default());
        }
        self.lines.push(label.into().style(ink(theme::FAINT)));
        self.add(words, style);
    }
}

fn work(text: &mut Text, leg: &Leg, detail: &LegDetail) {
    let words = ink(theme::INK);
    for v in &leg.verdicts {
        let (label, style) = match v.outcome.as_str() {
            "accepted" => ("Measured, a real gain", bold(theme::GAIN)),
            "worse" => ("Measured, a real loss", bold(theme::INK)),
            _ => ("Measured", words),
        };
        let found = match v.outcome.as_str() {
            "worse" => worth(&v.origin, v.mean, v.unit.as_deref()),
            _ => capital(&result(v)),
        };
        text.part(label, &found, style);
    }
    let Some(result) = &detail.result else {
        let why = match leg.state.as_str() {
            "waiting" => "It goes on when its measurement is back.",
            _ if leg.is_live() => "It reports when it ends.",
            _ => trouble(leg),
        };
        return text.part("What it says", why, words);
    };
    let answer = match result.answer.as_str() {
        "decisive" => "It answers the question. ",
        "partial" => "It answers part of the question. ",
        "blocked" => "It could not do the work. ",
        _ => "",
    };
    let says = format!("{answer}{}", result.summary);
    text.part("What it says", &says, words);
    let star = Span::styled("✦ ", ink(theme::SURPRISE));
    let label = Line::from_iter([star, Span::raw("What surprised it")]);
    text.part(label, &result.surprises.join("\n"), words);
    text.part("What it left", &result.unfinished, words);
    text.part("It rests on", &result.evidence.join(", "), ink(theme::MUTE));
}

/// The brief word for word, its headings bold.
fn brief(text: &mut Text, detail: &LegDetail) {
    if detail.brief.trim().is_empty() {
        text.add("No brief on record", ink(theme::FAINT));
    }
    for l in detail.brief.lines() {
        let heading = l.starts_with('#').then(|| bold(theme::INK));
        text.add(l, heading.unwrap_or(ink(theme::MUTE)));
    }
}

fn talk(page: &mut Text, app: &App, leg: &Leg, detail: &LegDetail) {
    let first = if !leg.can_debrief() {
        "It answers once it has ended, so that a question never disturbs its work."
    } else if app.demo {
        "No other leg reads what you say here, and it changes no result."
    } else {
        NO_LIVE_DEBRIEF
    };
    page.add(first, ink(theme::MUTE));
    for (role, said) in &detail.talk {
        if role == "owner" {
            page.part("You", said, ink(theme::INK));
        } else {
            page.part(leg.family.clone(), said, ink(theme::MUTE));
        }
    }
    // What was just sent and is not in the ledger yet.
    match &app.busy {
        Some((Act::Debrief { leg: to, text }, _)) if *to == leg.id => {
            page.part("You", text, ink(theme::INK));
        }
        _ => {}
    }
}
