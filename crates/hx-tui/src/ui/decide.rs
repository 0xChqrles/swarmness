//! Decide: what needs the owner, and what happens if they say yes.
//!
//! A list of names, and the one in front with its two answers right under the words. Blind pairs
//! get a stage of their own, where only the two texts are in sight.

mod stage;
mod words;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use self::words::{can_approve, command, sheet as read, LEASE_HOURS};
pub use self::words::{proposal_title, title};
use crate::actions::{Act, Pick};
use crate::app::{App, Intent, Purpose, Tone};
use crate::data::{Ask, Snapshot};
use crate::kit::{
    bold, clear, column, editor, ink, inset, level, lift, row, scrollbar, spans, Cursor, Scroll,
};
use crate::text::{count, width};
use crate::theme;
use crate::ui::{headline, held_up, list, page, Entry, Hint, Item};

/// Seconds during which answers are ignored after the item in front went away, so that a key
/// still held down cannot start on the next one.
const SETTLE: f64 = 0.4;
/// From this width the list and the sheet stand side by side.
const TWO_COLUMNS: u16 = 100;

#[derive(Debug, Clone, Default)]
pub struct State {
    pile: Cursor,
    /// On a narrow screen: the sheet is in front of the list.
    open: bool,
    /// The blind pairs have the whole screen.
    stage: bool,
    pair: Cursor,
    lean: Option<Pick>,
    /// When the pair in front was first shown.
    shown_at: Option<f64>,
    scroll: Scroll,
    /// Rows the scrolled text has on screen.
    room: u16,
    /// When the selection last moved by itself.
    moved_at: Option<f64>,
    /// Set by the drawing code: one column only.
    narrow: bool,
    /// Line to scroll to when what a yes would let go is out of sight.
    unseen: Option<usize>,
}

/// What waits, then what is approved and can still be taken back.
fn pile(snap: &Snapshot) -> Vec<Ask> {
    let approved = snap.approved.iter().cloned().map(Ask::Approval);
    snap.asks.iter().cloned().chain(approved).collect()
}

/// Finds the selected item and the pair in front again after a reload. When one of them is gone
/// its neighbour is selected, nothing stays armed, and answers wait a moment.
fn sync(app: &mut App) -> Vec<Ask> {
    let pile = pile(&app.snap);
    let keys: Vec<String> = pile.iter().map(Ask::key).collect();
    let pairs: Vec<String> = app.snap.pairs.iter().map(|p| p.key()).collect();
    let state = &mut app.decide;
    let (item, pair) = (state.pile.clone(), state.pair.clone());
    state.pile.follow(&keys);
    state.pair.follow(&pairs);
    let gone = item.id().is_some() && item.id() != state.pile.id();
    let next = pair.id().is_some() && pair.id() != state.pair.id();
    if gone {
        state.stage = false;
        state.open &= !pile.is_empty();
    }
    if next {
        state.lean = None;
        state.shown_at = None;
    }
    if gone || (next && state.stage) {
        state.scroll = Scroll::default();
        state.moved_at = Some(app.time);
        let writing = is_writing(app) && app.overlays.is_empty();
        if app.armed.is_some() || writing {
            // Puts the text away as a draft, and lets go of what was armed.
            let front = app.decide.pile.id().unwrap_or_default().to_string();
            app.decide_on(&front);
            app.say(Tone::Plain, "Answered elsewhere: it no longer waits");
        }
    }
    pile
}

fn is_writing(app: &App) -> bool {
    app.is_composing(|p| matches!(p, Purpose::Reject { .. } | Purpose::Reopen { .. }))
}

fn settled(app: &App) -> bool {
    app.decide.moved_at.is_none_or(|t| app.time - t >= SETTLE)
}

fn current(app: &App) -> Option<Ask> {
    let id = app.decide.pile.id()?;
    pile(&app.snap).into_iter().find(|a| a.key() == id)
}

// ------------------------------------------------------------------ answers

/// An answer, by its key or by a click.
struct Control {
    key: &'static str,
    word: String,
    intent: Intent,
    /// Enter does it now.
    armed: bool,
    off: bool,
}

fn answers(app: &App, ask: &Ask) -> Vec<Control> {
    let mut out = Vec::new();
    let mut put = |key, word: &str, intent: Intent| {
        let armed = matches!(&intent, Intent::Arm(act) if app.is_armed(|on| on == &**act));
        out.push(Control {
            key,
            word: word.to_string(),
            intent,
            armed,
            off: app.busy.is_some() || (app.armed.is_some() && !armed),
        });
    };
    let arm = |act| Intent::Arm(Box::new(act));
    let press = |c| Intent::Press(KeyCode::Char(c));
    match ask {
        Ask::Proposal(p) => {
            put("a", "Accept", arm(Act::AcceptProposal { id: p.id.clone() }));
            put("x", "Decline", press('x'));
        }
        Ask::Approval(a) if a.is_handed() => {}
        Ask::Approval(a) if a.is_approved() => {
            put("x", "Take it back", arm(Act::Decline(a.clone())));
        }
        Ask::Approval(a) => {
            if can_approve(a) && app.decide.unseen.is_some() {
                put("a", "Approve", press('a'));
            } else if can_approve(a) {
                put("a", "Approve", arm(Act::Approve(a.clone())));
            }
            put("x", "Decline", arm(Act::Decline(a.clone())));
        }
        Ask::Ratings(_) => put("⏎", "Begin", Intent::Press(KeyCode::Enter)),
        Ask::Alert(a) if matches!(&*a.kind, "no_lease" | "lease_expired" | "lease_ending") => {
            let hours = LEASE_HOURS;
            put(
                "a",
                &format!("Give it {hours} h"),
                arm(Act::Lease { hours }),
            );
        }
        Ask::Alert(_) if reason_for(ask).is_some() => put("a", "Reopen", press('a')),
        Ask::Alert(_) => {}
    }
    if command(&app.snap, ask).is_some() {
        put("c", "Copy the command", press('c'));
    }
    out
}

/// What the owner writes before this answer is given.
fn reason_for(ask: &Ask) -> Option<Purpose> {
    match ask {
        Ask::Proposal(p) => Some(Purpose::Reject {
            proposal: p.id.clone(),
        }),
        Ask::Alert(a) if matches!(&*a.kind, "question_blocked" | "refused_by_safeguards") => {
            a.record.clone().map(|target| Purpose::Reopen { target })
        }
        _ => None,
    }
}

/// Gets the answer behind a key ready. That needs the sheet in sight, and a moment after another
/// one went away.
fn answer(app: &mut App, ask: &Ask, key: &str) {
    if app.decide.narrow && !app.decide.open || !settled(app) {
        return;
    }
    let found = answers(app, ask).into_iter().find(|a| a.key == key);
    match (found.map(|a| a.intent), reason_for(ask)) {
        (Some(Intent::Arm(act)), _) => app.arm(*act),
        (Some(_), Some(purpose)) => app.compose(purpose),
        (Some(_), None) => {
            if let Some(at) = app.decide.unseen {
                app.decide.scroll.at = at;
                app.say(Tone::Plain, "Read it first, then a again");
            }
        }
        (None, _) => {}
    }
}

// ------------------------------------------------------------------ contract

pub fn hints(app: &App) -> Vec<Hint> {
    let state = &app.decide;
    let more = state.scroll.at < state.scroll.max;
    let mut out = Vec::new();
    if state.stage {
        out.extend(more.then_some(("↓", "read on")));
        out.push(("esc", "back"));
        return out;
    }
    let Some(ask) = current(app) else {
        return out;
    };
    if state.narrow && state.open {
        out.push(("esc", "back"));
        out.extend(more.then_some(("↓", "read on")));
    } else {
        out.push(("↑↓", "choose"));
        if state.narrow || focused(app).is_some() {
            out.push(("⏎", "open"));
        }
    }
    if matches!(ask, Ask::Approval(_)) && command(&app.snap, &ask).is_none() {
        out.push(("c", "copy the hash"));
    }
    out
}

pub fn focused(app: &App) -> Option<String> {
    if app.decide.stage {
        return None;
    }
    match current(app)? {
        Ask::Alert(a) => a.record,
        Ask::Approval(a) => Some(a.id().to_string()),
        Ask::Proposal(p) => Some(p.id),
        Ask::Ratings(_) => None,
    }
}

/// A click on the list: the second one opens.
pub fn select(app: &mut App, id: &str) {
    match current(app).filter(|a| a.key() == id) {
        Some(ask) => {
            app.disarm();
            open(app, &ask);
        }
        None => show(app, id),
    }
}

/// Puts the item in front, wherever the owner comes from.
pub fn show(app: &mut App, id: &str) {
    // An alert about an approved action is shown as the action itself.
    let about = id.strip_prefix("alert:").and_then(|a| a.rsplit(':').next());
    let keys = pile(&app.snap).into_iter().map(|a| a.key());
    let Some(key) = keys
        .into_iter()
        .find(|k| k == id || Some(k.as_str()) == about)
    else {
        app.say(Tone::Plain, "It no longer waits for you");
        return;
    };
    app.disarm();
    if app.decide.pile.id() != Some(key.as_str()) {
        app.decide.pile.select(key);
        app.decide.stage = false;
        app.decide.scroll = Scroll::default();
    }
}

/// What was in front is answered and stays on the list as approved: the next one that waits comes
/// in front of it.
pub fn move_on(app: &mut App, id: &str) {
    let last = app.snap.asks.len().saturating_sub(1);
    let next = app.decide.pile.index().min(last);
    if app.decide.pile.id() != Some(id) {
        return;
    }
    if let Some(ask) = app.snap.asks.get(next) {
        app.decide.pile.select(ask.key());
        app.decide.scroll = Scroll::default();
        app.decide.moved_at = Some(app.time);
    }
}

/// Enter: the pairs, the sheet where the list hides it, then the page of the record.
fn open(app: &mut App, ask: &Ask) {
    let state = &mut app.decide;
    if let Ask::Ratings(_) = ask {
        state.stage = true;
        state.scroll = Scroll::default();
    } else if state.narrow && !state.open {
        state.open = true;
        state.scroll = Scroll::default();
    } else if let Some(id) = focused(app) {
        app.open(&id);
    }
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    let pile = sync(app);
    let Some(ask) = current(app) else {
        return false;
    };
    if app.decide.stage {
        return stage::key(app, key.code);
    }
    let reading = app.decide.narrow && app.decide.open;
    let up = matches!(key.code, KeyCode::Up | KeyCode::Char('k'));
    let by = if up { -1 } else { 1 };
    match key.code {
        KeyCode::Down | KeyCode::Up | KeyCode::Char('j' | 'k') if reading => {
            app.decide.scroll.by(by);
        }
        KeyCode::Down | KeyCode::Up | KeyCode::Char('j' | 'k') => {
            let keys: Vec<String> = pile.iter().map(Ask::key).collect();
            app.decide.pile.step(&keys, by);
            app.decide.scroll = Scroll::default();
        }
        KeyCode::Enter if settled(app) => open(app, &ask),
        KeyCode::Enter => {}
        KeyCode::Esc if reading => app.decide.open = false,
        KeyCode::Char('a') => answer(app, &ask, "a"),
        KeyCode::Char('x') => answer(app, &ask, "x"),
        KeyCode::Char('c') => {
            let hash = match &ask {
                Ask::Approval(a) => Some(a.digest().to_string()),
                _ => None,
            };
            if let Some(text) = command(&app.snap, &ask).or(hash) {
                app.copy = Some(text);
                app.say(Tone::Plain, "Copied");
            }
        }
        code => return scroll_key(&mut app.decide, code),
    }
    true
}

fn scroll_key(state: &mut State, code: KeyCode) -> bool {
    let page = state.room.saturating_sub(1).max(1) as isize;
    match code {
        KeyCode::PageDown => state.scroll.by(page),
        KeyCode::PageUp => state.scroll.by(-page),
        KeyCode::Home => state.scroll.at = 0,
        KeyCode::End => state.scroll.at = state.scroll.max,
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------- drawing

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let pile = sync(app);
    app.decide.narrow = area.width < TWO_COLUMNS;
    if app.decide.stage {
        return stage::draw(app, buf, area);
    }
    let ask = current(app);
    if app.decide.narrow {
        if let Some(ask) = ask.filter(|_| app.decide.open) {
            return sheet(app, buf, page(area), &ask);
        }
        let room = headline(buf, page(area), &sentence(app));
        return names(app, buf, room, &pile);
    }
    let w = (area.width - 4).min(124);
    let room = headline(buf, column(area, (area.width - w) / 2, w), &sentence(app));
    let side = w * 2 / 5;
    names(app, buf, column(room, 0, side), &pile);
    if let Some(ask) = ask {
        sheet(app, buf, column(room, side + 4, w), &ask);
    }
}

/// How much waits, and what only the owner can set right.
fn sentence(app: &App) -> String {
    let mut out = match app.snap.waiting() {
        0 => "Nothing needs you.".to_string(),
        1 => "1 thing needs you.".to_string(),
        n => format!("{} need you.", count(n, "thing")),
    };
    // Plans that rest come back by themselves.
    if let Some(why) = held_up(app).filter(|w| !w.starts_with("Every plan rests")) {
        out.push_str(&format!(" {why}."));
    }
    out
}

fn names(app: &mut App, buf: &mut Buffer, area: Rect, pile: &[Ask]) {
    let mut entries: Vec<Entry> = Vec::new();
    for (i, ask) in pile.iter().enumerate() {
        if i == app.snap.asks.len() {
            entries.push(Entry::Heading("Approved, not sent yet".to_string()));
        }
        entries.push(Entry::Item(Item {
            id: ask.key(),
            title: title(&app.snap, ask),
            ..Item::default()
        }));
    }
    let mut cursor = std::mem::take(&mut app.decide.pile);
    list(app, buf, area, &entries, &mut cursor);
    app.decide.pile = cursor;
}

/// The words, and the answers right under them.
fn sheet(app: &mut App, buf: &mut Buffer, area: Rect, ask: &Ask) {
    let lines = read(app, ask, area.width);
    let writing = is_writing(app);
    let foot = if writing { 3 } else { control_height(area) };
    let words = level(area, 0, area.height.saturating_sub(foot + 1));
    let from = app.decide.scroll.fit(lines.len(), words.height);
    app.decide.room = words.height;
    let is_out = |i: usize| i < from || i >= from + words.height as usize;
    let vital = lines.iter().position(|l| l.vital);
    let end = lines.iter().rposition(|l| l.vital);
    // The line above it names it.
    app.decide.unseen = vital
        .filter(|i| is_out(*i) || end.is_some_and(is_out))
        .map(|i| i.saturating_sub(1));
    for (y, l) in (0..words.height).zip(&lines[from..]) {
        let at = row(words, y);
        if let Some(id) = &l.link {
            if app.hovers(at) {
                lift(buf, at);
            }
            app.hit(at, Intent::Open(id.clone()));
        }
        let parts = [
            (l.number.as_str(), l.number_style),
            (l.text.as_str(), l.style),
        ];
        spans(buf, at, 0, &parts);
    }
    scrollbar(buf, words, from, lines.len());

    let under = level(area, (lines.len() as u16).min(words.height) + 1, foot);
    if writing {
        return reason(app, buf, under);
    }
    let list = answers(app, ask);
    controls(app, buf, under, &list);
}

/// Where a reason is typed, in the place of the answers.
fn reason(app: &App, buf: &mut Buffer, area: Rect) {
    let Some((purpose, composer)) = &app.composer else {
        return;
    };
    let hint = match purpose {
        Purpose::Reopen { .. } => "What should the next leg know?",
        _ => "Why not? You may leave this empty.",
    };
    clear(buf, area, theme::LIFT);
    editor(buf, inset(area, 1), composer, app.blink(), hint);
}

fn control_height(area: Rect) -> u16 {
    if area.height >= 20 {
        3
    } else {
        1
    }
}

fn controls(app: &mut App, buf: &mut Buffer, area: Rect, list: &[Control]) {
    let pad = if area.height > 1 { 3 } else { 1 };
    let mut x = 0;
    for c in list {
        let at = column(
            area,
            x,
            (width(c.key) + 2 + width(&c.word)) as u16 + 2 * pad,
        );
        // One answer is ready: the others keep their place and are not drawn.
        if c.off && list.iter().any(|a| a.armed) {
            x += at.width + 2;
            continue;
        }
        let (bg, key, word) = match (c.armed, c.off) {
            (true, _) => (theme::SIGNAL, theme::BG, theme::BG),
            (_, true) => (theme::LIFT, theme::GHOST, theme::GHOST),
            _ if app.hovers(at) => (theme::HAIR, theme::SIGNAL, theme::INK),
            _ => (theme::LIFT, theme::SIGNAL, theme::INK),
        };
        clear(buf, at, bg);
        let mark = if c.armed { "⏎" } else { c.key };
        let parts = [(mark, bold(key)), ("  ", ink(word)), (&*c.word, bold(word))];
        spans(buf, inset(at, pad), at.height / 2, &parts);
        app.hit(at, c.intent.clone());
        x += at.width + 2;
    }
}
