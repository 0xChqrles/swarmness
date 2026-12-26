//! Which of the four screens is shown, its one sentence, and how each is drawn.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{pick, shown, Account, Pick, Want, FAILED_LAST, VENDORS};
use hx_bench::ask::clock;
use hx_bench::services::address;
use hx_core::keeper::{
    in_use, Call, Instrument, InstrumentState, Message, Role, Session, SessionEnd, SessionState,
    Task, TaskState, Who, ENDED, FAILED,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::data::View;
use super::{place_of, App, Front, Item};
use crate::fx;
use crate::kit::{
    self, bold, clear, column, editor, hint, ink, inset, level, lift, line, paragraph, right, row,
    scrollbar, spans,
};
use crate::text::{count, cut, width, wrap};
use crate::theme;

/// Smallest window that still shows something useful, as for `hx tui`.
const LEAST: (u16, u16) = (40, 12);
/// Text wider than this is hard to read.
const WIDEST: u16 = 72;

const ACCESS: &str = "Agents work under your own user, with full access to this Mac and the \
    network. Nothing asks you first.";
const PAID_USAGE: &str =
    "Switch off paid extra usage in this account's settings first: hx cannot do \
    that for you.";
/// The most that a sentence holds of a tool's or the keeper's own words.
const WORDS_CHARS: usize = 120;
const KEEPER: &str = "The keeper";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Accounts,
    Goal,
    Talk,
    Work,
}

pub fn screen_of(v: &View) -> Screen {
    if v.accounts.is_empty() || v.goal.is_none() && !v.accounts.iter().any(|a| a.signed_in) {
        Screen::Accounts
    } else if v.goal.is_none() {
        Screen::Goal
    } else if v.tasks.is_empty() {
        Screen::Talk
    } else {
        Screen::Work
    }
}

/// The sentence of the screens `Talk` and `Work`.
pub fn sentence(v: &View, now: DateTime<Utc>) -> String {
    let Standing { says, asks, .. } = standing(v, now);
    format!("{says} {asks}").trim_end().to_string()
}

/// What Enter on the empty field does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Offers {
    GoOn,
    SignIn(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mood {
    Plain,
    /// Nothing goes on before something changes.
    Blocked,
}

/// How the goal stands: a sentence, and what follows from it in a fainter one.
pub(super) struct Standing {
    says: String,
    asks: &'static str,
    mood: Mood,
    pub(super) offers: Option<Offers>,
}

/// The first row of the table in the specification that applies.
pub(super) fn standing(v: &View, now: DateTime<Utc>) -> Standing {
    if v.stopped {
        let says = "Stopped.".to_string();
        return blocked(says, "Enter goes on.", Some(Offers::GoOn));
    }
    if let Some(trouble) = &v.trouble {
        return blocked(trouble.clone(), "", None);
    }
    if let Some(says) = at_work(v) {
        return plain(says, "");
    }
    if let Some(blocked) = no_account(v, now).or_else(|| no_named_account(v)) {
        return blocked;
    }
    if let Some(says) = what_comes(v, now) {
        return plain(says, "");
    }
    match given(v) {
        Some(place) => plain(format!("It is {place}."), ""),
        None => plain("No agent is at work.".to_string(), "Tell me how to go on."),
    }
}

fn plain(says: String, asks: &'static str) -> Standing {
    Standing {
        says,
        asks,
        mood: Mood::Plain,
        offers: None,
    }
}

fn blocked(says: String, asks: &'static str, offers: Option<Offers>) -> Standing {
    Standing {
        says,
        asks,
        mood: Mood::Blocked,
        offers,
    }
}

/// Why no account can start a session. While one can, the list of the accounts tells the rest.
fn no_account(v: &View, now: DateTime<Utc>) -> Option<Standing> {
    let Pick::Wait { until, .. } = pick(&v.accounts, &BTreeMap::new(), None, now) else {
        return None;
    };
    let all: Vec<&Account> = v.accounts.iter().collect();
    if let Some(blocked) = for_the_owner(&all) {
        return Some(blocked);
    }
    let until = until?;
    let at = clock(until, now);
    Some(match failed_last(v, until) {
        Some(failed) => blocked(format!("{failed} I try again at {at}."), "", None),
        None => {
            let says = format!("Every account is used up until {at}.");
            blocked(says, "I go on then.", None)
        }
    })
}

/// What only the owner can change about these accounts.
fn for_the_owner(all: &[&Account]) -> Option<Standing> {
    if let Some(out) = all.iter().find(|a| !a.signed_in) {
        let says = format!("{} is signed out.", account_name(&out.id));
        let sign_in = Offers::SignIn(out.id.clone());
        return Some(blocked(says, "Enter signs in.", Some(sign_in)));
    }
    let paid = all.iter().find(|a| a.limits.is_paid)?;
    let says = format!("Paid extra usage is on for {}.", account_name(&paid.id));
    let asks = "Switch it off in its settings; I check again.";
    Some(blocked(says, asks, None))
}

/// The same when every open task names an account that only the owner can make usable again.
fn no_named_account(v: &View) -> Option<Standing> {
    let open = v.tasks.iter().filter(|t| t.state == TaskState::Open);
    // One that names none can start.
    let wants: Option<Vec<Want>> = open.map(|t| Want::read(t.model.as_deref()?)).collect();
    let wants = wants?;
    let first = wants.first()?;
    if wants.iter().any(|want| want.can_be_met(&v.accounts)) {
        return None;
    }
    let named = v.accounts.iter().filter(|a| first.fits(&a.id));
    for_the_owner(&named.collect::<Vec<_>>()).or_else(|| {
        let name = first.account.as_deref().unwrap_or(first.vendor.as_str());
        let says = format!("{} is not connected.", account_name(name));
        Some(blocked(says, "Tell me how to go on.", None))
    })
}

/// The agents that run now.
fn at_work(v: &View) -> Option<String> {
    let live: Vec<&Session> = v.sessions.iter().filter(|s| is_live(s)).collect();
    if live.is_empty() || !v.running {
        return None;
    }
    let workers = live.iter().filter(|s| s.role == Role::Worker).count();
    Some(match workers {
        0 => "The keeper is thinking.".to_string(),
        1 => "1 worker is on it.".to_string(),
        _ => format!("{} are on it.", count(workers, "worker")),
    })
}

/// What goes on by itself while no agent runs. `None` when nothing is left to do.
fn what_comes(v: &View, now: DateTime<Utc>) -> Option<String> {
    if v.running && v.calls.iter().any(|c| c.end.is_none()) {
        return Some("An instrument is at work.".to_string());
    }
    if v.running && is_all_done(v, now) {
        return None;
    }
    Some(match next_time(v, now).filter(|_| v.running) {
        Some(at) => format!("I go on at {}.", clock(at, now)),
        None => "I go on in a moment.".to_string(),
    })
}

fn is_live(s: &Session) -> bool {
    s.state == SessionState::Started
}

fn last_word(v: &View, who: Who) -> Option<&Message> {
    v.messages.iter().rev().find(|m| m.who == who)
}

/// `Last result, t3.2: 41 of 44 checks pass`, word for word: hx does not know what it means. A call
/// that was given no version is not shown.
fn last_result(v: &View) -> Option<String> {
    let by_itself = |c: &&Call| {
        let end = c.end.as_deref();
        end.is_some_and(|end| end == ENDED || end.starts_with(FAILED))
    };
    let of_versions = v.calls.iter().filter(|c| c.version.is_some());
    let last = of_versions.filter(by_itself).max_by_key(|c| c.ended_at)?;
    let version = last.version.as_deref()?;
    Some(format!("Last result, {version}: {}", last.result()))
}

fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

/// A line of somebody else's words for a place inside a sentence.
fn short(line: &str) -> String {
    let line = line.trim().trim_end_matches('.');
    match line.char_indices().nth(WORDS_CHARS) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line.to_string(),
    }
}

/// Where the version is that the keeper gave last.
fn given(v: &View) -> Option<String> {
    let given = v.messages.iter().rev().find(|m| m.result.is_some())?;
    if let Some(branch) = &given.branch {
        return Some(format!("on branch {branch}"));
    }
    let folder = given.folder.as_ref()?.file_name()?.to_string_lossy();
    Some(format!("in the folder {folder}"))
}

fn instrument_line(v: &View, now: DateTime<Utc>) -> String {
    let first = |o: &Instrument| short(first_line(&o.text));
    match in_use(&v.instruments)[..] {
        [] => {
            let why = v.instruments.last().map(|o| format!(" {}.", first(o)));
            let why = why.unwrap_or_default();
            format!("No instrument: the keeper decides by itself.{why}")
        }
        [o] => {
            let since = clock(o.at, now);
            format!("Instrument {}, since {since}: {}.", o.name, first(o))
        }
        ref all => {
            let names: Vec<&str> = all.iter().map(|o| o.name.as_str()).collect();
            format!("Instruments: {}.", names.join(", "))
        }
    }
}

/// One entry of the history, without its name.
fn what_was_set(o: &Instrument) -> String {
    let first = first_line(&o.text);
    match o.state {
        InstrumentState::InUse => first.to_string(),
        InstrumentState::Dropped => format!("Not in use any more: {first}"),
    }
}

/// Why the account that opens first is closed, when no limit closed it.
fn failed_last(v: &View, until: DateTime<Utc>) -> Option<String> {
    let is_it = |a: &&Account| {
        let closed = a.limits.closed.get("");
        closed.is_some_and(|c| c.until == until && c.why == FAILED_LAST)
    };
    let id = &v.accounts.iter().find(is_it)?.id;
    let its = |s: &&Session| s.account == *id && s.end == Some(SessionEnd::Failed);
    let words = v.sessions.iter().rev().find(its)?.words.as_deref();
    let words = short(words.unwrap_or("it gave no reason"));
    let name = account_name(id);
    Some(format!("The last session of {name} failed: {words}."))
}

/// The owner has written since the keeper last started, and it is not at work.
fn is_owner_waiting(v: &View) -> bool {
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    let Some(owner) = last_word(v, Who::Owner) else {
        return false;
    };
    keeper.is_none_or(|k| !is_live(k) && k.started_at < owner.at)
}

/// The keeper was the last to end, in good order, and left nothing that would start it again.
fn is_all_done(v: &View, now: DateTime<Utc>) -> bool {
    let is_unfinished = |t: &Task| matches!(t.state, TaskState::Open | TaskState::Running);
    let last = v.sessions.iter().max_by_key(|s| s.ended_at);
    let is_at_rest = last.is_some_and(|s| {
        let asked = s.wake_at.is_some_and(|at| at > now);
        s.role == Role::Keeper && s.end == Some(SessionEnd::Ended) && !asked
    });
    is_at_rest && !v.tasks.iter().any(is_unfinished) && !is_owner_waiting(v)
}

/// When the next thing happens by itself: the keeper asked for a time, or an account opens again.
fn next_time(v: &View, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    let asked = keeper.and_then(|k| k.wake_at);
    let limits = v.accounts.iter().flat_map(|a| a.limits.closed.values());
    let opens = limits.map(|c| c.until);
    asked.into_iter().chain(opens).filter(|t| *t > now).min()
}

/// `codex-1` is ChatGPT 1.
pub(super) fn account_name(id: &str) -> String {
    let (tool, number) = id.split_once('-').unwrap_or((id, ""));
    let vendor = VENDORS.into_iter().find(|v| v.as_str() == tool);
    let name = vendor.map_or(tool, |v| shown(v));
    format!("{name} {number}").trim_end().to_string()
}

/// `connected, 61 % used`. A window that has begun again says nothing about its use.
fn account_state(a: &Account, now: DateTime<Utc>) -> String {
    if !a.signed_in {
        return "signed out".to_string();
    }
    if a.limits.is_paid {
        return "paid extra usage is on".to_string();
    }
    let is_old = a.limits.resets_at.is_some_and(|t| t <= now);
    match a.limits.used.filter(|_| !is_old) {
        Some(used) => format!("connected, {:.0} % used", used * 100.0),
        None => "connected".to_string(),
    }
}

// ------------------------------------------------------------------------------------- drawing

/// Lines of text in one style each, ready for a column of a given width.
struct Text {
    width: u16,
    lines: Vec<(String, Style)>,
}

impl Text {
    fn new(area: Rect) -> Self {
        Self {
            width: area.width,
            lines: Vec::new(),
        }
    }

    fn say(&mut self, text: &str, style: Style) {
        for l in wrap(text, self.width as usize) {
            self.lines.push((l, style));
        }
    }

    fn height(&self) -> u16 {
        u16::try_from(self.lines.len()).unwrap_or(u16::MAX)
    }

    /// Draws from line `skip` on. Returns the room under it.
    fn draw(&self, buf: &mut Buffer, area: Rect, skip: usize) -> Rect {
        for (y, (text, style)) in self.lines.iter().skip(skip).enumerate() {
            let Some(y) = u16::try_from(y).ok().filter(|y| *y < area.height) else {
                break;
            };
            line(buf, area, y, text, *style);
        }
        level(area, self.height(), area.height)
    }
}

pub(super) fn draw(app: &mut App, buf: &mut Buffer) {
    let area = buf.area;
    clear(buf, area, theme::BG);
    if area.width < LEAST.0 || area.height < LEAST.1 {
        let text = format!("Needs {} by {}", LEAST.0, LEAST.1);
        line(buf, area, 0, &text, ink(theme::MUTE));
        return fx::finish(buf, app.depth);
    }
    let w = (area.width - 4).min(WIDEST);
    // A large window has air above the text, a small one has none to give.
    let (top, foot) = match area.height {
        0..=29 => (1, 1),
        h => (h / 6, 2),
    };
    let page = column(area, (area.width - w) / 2, w);
    let page = level(page, top, area.height - top - foot);
    match (&app.front, app.screen()) {
        (Front::History(chosen), _) => history(app, buf, page, *chosen),
        (Front::Papers(..), _) => papers(app, buf, page),
        (_, None) => {
            let words = app.fault.as_deref().unwrap_or_default();
            paragraph(buf, page, 0, 0, words, ink(theme::INK));
        }
        (_, Some(Screen::Accounts)) => accounts(app, buf, page),
        (_, Some(Screen::Goal)) => goal(app, buf, page),
        (_, Some(Screen::Talk)) => work(app, buf, page, None),
        (_, Some(Screen::Work)) => {
            let instrument = instrument_line(&app.view, app.now);
            work(app, buf, page, Some(&instrument));
        }
    }
    if let Front::Menu(chosen) = app.front {
        menu(app, buf, area, chosen);
    }
    fx::finish(buf, app.depth);
}

/// The last line of a page: what just happened, else what the keys do. A long message grows
/// upward. Returns the room above.
fn footer(app: &App, buf: &mut Buffer, page: Rect, keys: &[(&str, &str)]) -> Rect {
    let words = app.busy.or(app.note.as_deref()).or(app.fault.as_deref());
    let mut text = Text::new(page);
    text.say(words.unwrap_or_default(), ink(theme::INK));
    let high = text.height().min(page.height / 2);
    let at = level(page, page.height - high, high);
    text.draw(buf, at, 0);
    if words.is_none() {
        let mut x = 0;
        for (key, does) in keys {
            x += hint(buf, at, x, key, does, theme::MUTE);
        }
    }
    level(page, 0, page.height - high - 1)
}

/// The box to write in, as high as its text needs. What is on its way stands in it, faint.
fn field(app: &mut App, buf: &mut Buffer, area: Rect) {
    clear(buf, area, theme::LIFT);
    let pad = u16::from(area.height > 2);
    let text = level(inset(area, 2), pad, area.height - 2 * pad);
    app.box_width = text.width as usize;
    let has_cursor = !matches!(app.front, Front::Menu(_));
    editor(buf, text, &app.composer, has_cursor, &app.sent);
}

fn field_height(app: &App, area: Rect) -> u16 {
    let (rows, ..) = app.composer.layout(area.width.saturating_sub(4) as usize);
    let pad = if area.height < 12 { 0 } else { 2 };
    let most = (area.height / 3).max(1);
    u16::try_from(rows.len()).unwrap_or(most).clamp(1, most) + pad
}

/// A line of air between two parts of a page, where the window has one to give.
fn air(room: Rect) -> u16 {
    u16::from(room.height >= 10)
}

/// The field at the foot of the page, where it stays, and the keys under it. Returns the room
/// above.
fn write_below(app: &mut App, buf: &mut Buffer, page: Rect) -> Rect {
    let is_typing = !app.composer.text().trim().is_empty();
    let mut keys = Vec::new();
    if is_typing {
        keys.push(("⏎", "send"));
    }
    keys.push(("esc", "menu"));
    let room = footer(app, buf, page, &keys);
    let high = field_height(app, room);
    let at = level(room, room.height - high, high);
    field(app, buf, at);
    level(room, 0, room.height - high - 1)
}

/// The middle of a page, which scrolls when it does not fit.
fn scrolled(app: &mut App, buf: &mut Buffer, area: Rect, text: &Text) {
    let at = app.scroll.fit(text.lines.len(), area.height);
    text.draw(buf, area, at);
    let with_gap = Rect {
        width: area.width + 1,
        ..area
    };
    scrollbar(buf, with_gap, at, text.lines.len());
}

fn say_standing(buf: &mut Buffer, area: Rect, standing: &Standing) -> Rect {
    let tone = match standing.mood {
        Mood::Blocked => theme::STOP,
        _ => theme::INK,
    };
    let mut text = Text::new(area);
    text.say(&standing.says, bold(tone));
    let under = text.draw(buf, area, 0);
    if standing.asks.is_empty() {
        return under;
    }
    let ask = ink(theme::MUTE);
    let last = text.lines.last().map_or(0, |l| width(&l.0) as u16 + 1);
    if last + width(standing.asks) as u16 <= area.width {
        let beside = level(area, text.height() - 1, 1);
        line(buf, column(beside, last, area.width), 0, standing.asks, ask);
        return under;
    }
    line(buf, under, 0, standing.asks, ask);
    level(under, 1, under.height)
}

fn goal(app: &mut App, buf: &mut Buffer, page: Rect) {
    let is_typing = !app.composer.text().trim().is_empty();
    // Shift and Enter is plain Enter in many terminals, so the key that always works is named.
    let keys = [("⏎", "start"), ("ctrl+j", "new line"), ("esc", "menu")];
    let room = footer(app, buf, page, &keys[if is_typing { 0 } else { 2 }..]);
    line(buf, room, 0, "What do you want?", bold(theme::INK));
    let under = level(room, 2, room.height);
    // The first words about a goal are often a paragraph: the box invites one.
    let least = (under.height / 4).min(5);
    let high = field_height(app, under).max(least);
    field(app, buf, level(under, 0, high));
    let mut start = Text::new(page);
    start.say(&app.start, ink(theme::FAINT));
    start.draw(buf, level(under, high + 1, under.height), 0);
}

/// How the goal stands, the tasks, and under them all that was said.
fn work(app: &mut App, buf: &mut Buffer, page: Rect, instrument: Option<&str>) {
    let room = write_below(app, buf, page);
    let room = pinned(app, buf, room, instrument);
    let gap = air(room);
    let mut room = say_standing(buf, room, &standing(&app.view, app.now));
    if let Some(result) = last_result(&app.view) {
        let mut text = Text::new(room);
        text.say(&result, ink(theme::MUTE));
        // It is short; only a very small window has no room for it and for what was said.
        let high = text.height().min(room.height / 2);
        text.draw(buf, level(room, 0, high), 0);
        room = level(room, high, room.height);
    }
    let (said, newest) = all_said(&app.view, app.now, room);
    let room = level(room, gap, room.height);
    let room = task_list(app, buf, room, gap, newest);
    scrolled(app, buf, room, &said);
}

/// What the keeper and the owner said, the newest first, with the goal at the end. The number is
/// how many lines it takes to see the keeper's newest words whole.
fn all_said(v: &View, now: DateTime<Utc>, area: Rect) -> (Text, u16) {
    let messages = v.messages.iter().map(|m| match m.who {
        Who::Keeper => (m.at, KEEPER.to_string(), Some(&m.text)),
        Who::Owner => (m.at, "You".to_string(), Some(&m.text)),
    });
    // One line in all, so that several hide no question. The panel has the whole text.
    let instruments = v.instruments.iter().map(|o| {
        let since = clock(o.at, now);
        let words = format!("Instrument {}, {since}: {}", o.name, what_was_set(o));
        (o.at, cut(&words, area.width as usize), None)
    });
    let mut all: Vec<_> = messages.chain(instruments).collect();
    all.sort_by_key(|(at, ..)| Reverse(*at));

    let mut text = Text::new(area);
    let mut newest = 0;
    let mut all = all.into_iter().peekable();
    while let Some((at, who, words)) = all.next() {
        if let Some(words) = words {
            // What may ask something of the owner stands out.
            let is_keeper = who == KEEPER;
            let tone = if is_keeper { theme::INK } else { theme::MUTE };
            text.say(&format!("{who}, {}", clock(at, now)), ink(theme::FAINT));
            text.say(words.trim(), ink(tone));
            if is_keeper && newest == 0 {
                newest = text.height();
            }
        } else {
            text.say(&who, ink(theme::FAINT));
        }
        let is_next_to_another = all.peek().is_some_and(|(.., next)| next.is_none());
        if words.is_some() || !is_next_to_another {
            text.say("", ink(theme::MUTE));
        }
    }
    text.say("The goal", ink(theme::FAINT));
    let goal = v.goal.as_deref().unwrap_or_default();
    text.say(goal.trim(), ink(theme::MUTE));
    (text, newest)
}

/// What the owner can always find at one place, above the field. Returns the room above.
fn pinned(app: &App, buf: &mut Buffer, room: Rect, instrument: Option<&str>) -> Rect {
    let page = app.view.port.map(|port| {
        let trouble = app.view.page_trouble.clone();
        trouble.unwrap_or_else(|| format!("Page: {}", address(port)))
    });
    let lines: Vec<&str> = instrument.into_iter().chain(page.as_deref()).collect();
    let high = lines.len() as u16;
    if high == 0 || room.height < high + 7 {
        return room;
    }
    for (y, words) in (0..).zip(lines) {
        line(buf, room, room.height - high + y, words, ink(theme::FAINT));
    }
    level(room, 0, room.height - high - air(room))
}

/// The tasks at work, then those that wait. They take at most half of the room, and in a small
/// window less, so that the first `newest` lines under them are in sight.
fn task_list(app: &App, buf: &mut Buffer, area: Rect, gap: u16, newest: u16) -> Rect {
    let of = |state| app.view.tasks.iter().filter(move |t| t.state == state);
    let all: Vec<&Task> = of(TaskState::Running).chain(of(TaskState::Open)).collect();
    if all.is_empty() {
        return area;
    }
    let left = area.height.saturating_sub(gap + newest);
    let most = left.min(area.height / 2).max(2) as usize;
    let shown = if all.len() > most {
        most - 1
    } else {
        all.len()
    };
    let mut y = 0;
    for task in &all[..shown] {
        let (mark, tone) = match task.state {
            TaskState::Running => ("●", theme::INK),
            _ => ("○", theme::MUTE),
        };
        let first = first_line(&task.text);
        spans(
            buf,
            area,
            y,
            &[(mark, ink(tone)), (" ", ink(tone)), (first, ink(tone))],
        );
        y += 1;
    }
    if shown < all.len() && y < area.height {
        let more = format!("  and {} more", all.len() - shown);
        line(buf, area, y, &more, ink(theme::FAINT));
        y += 1;
    }
    level(area, y + gap, area.height)
}

fn accounts(app: &mut App, buf: &mut Buffer, page: Rect) {
    let rows = app.account_rows();
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    app.chosen.follow(&ids);
    let chosen = app.chosen.index();
    let is_ready = screen_of(&app.view) != Screen::Accounts;
    let keys: &[(&str, &str)] = match &rows[chosen].does {
        None => &[("⏎", "go on")],
        Some(_) if is_ready => &[("⏎", "choose"), ("esc", "go on")],
        Some(_) => &[("⏎", "choose"), ("esc", "menu")],
    };
    let room = footer(app, buf, page, keys);
    line(buf, room, 0, "Which accounts may I use?", bold(theme::INK));
    let mut first = Text::new(page);
    first.say(PAID_USAGE, ink(theme::FAINT));
    first.draw(buf, level(room, 1, room.height), 0);
    let top = 1 + first.height();

    let first_add = app.view.accounts.len();
    let mut note = Text::new(page);
    note.say(ACCESS, ink(theme::FAINT));

    // In a small window the note scrolls and the list keeps half of the room.
    let gap = air(room);
    let between = if first_add > 0 { gap } else { 0 };
    let all = rows.len() as u16 + between;
    let most = room.height.saturating_sub(note.height() + top + 3 * gap);
    let list = level(room, top + gap, all.min(most.max(room.height / 2)));
    let place = |i: usize| i as u16 + if i >= first_add { between } else { 0 };
    let skip = (place(chosen) + 1).saturating_sub(list.height);
    for (i, item) in rows.iter().enumerate() {
        let Some(y) = place(i).checked_sub(skip) else {
            continue;
        };
        let at = row(list, y);
        if at.is_empty() {
            break;
        }
        let at = beside(at);
        let style = match i {
            _ if i == chosen => bold(theme::INK),
            _ if i < first_add => ink(theme::INK),
            _ => ink(theme::MUTE),
        };
        if i == chosen {
            lift(buf, at);
        }
        let inside = inset(at, 1);
        line(buf, inside, 0, &item.name, style);
        if let Some(account) = app.view.accounts.get(i) {
            let state = account_state(account, app.now);
            right(buf, inside, 0, &state, ink(theme::FAINT));
        }
    }
    let under = level(room, top + list.height + 3 * gap, room.height);
    scrolled(app, buf, under, &note);
}

/// A row that reaches one cell out on both sides, so that its text lines up with the page.
fn beside(area: Rect) -> Rect {
    Rect {
        x: area.x - 1,
        width: area.width + 2,
        ..area
    }
}

fn history(app: &App, buf: &mut Buffer, page: Rect, chosen: usize) {
    let room = footer(app, buf, page, &[("⏎", "look"), ("esc", "back")]);
    let title = app.instruments_word();
    line(buf, room, 0, title, bold(theme::INK));
    let list = level(room, 1 + air(room), room.height);
    let skip = (chosen as u16 + 1).saturating_sub(list.height);
    for (i, o) in app.view.instruments.iter().rev().enumerate() {
        let Some(at) = (i as u16).checked_sub(skip).map(|y| row(list, y)) else {
            continue;
        };
        if at.is_empty() {
            break;
        }
        let at = beside(at);
        let style = if i == chosen {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        let since = clock(o.at, app.now);
        let words = format!("{}  {since}  {}", o.name, what_was_set(o));
        line(buf, inset(at, 1), 0, &words, style);
    }
}

fn papers(app: &mut App, buf: &mut Buffer, page: Rect) {
    let room = footer(app, buf, page, &[("esc", "back")]);
    let Front::Papers(words, _) = &app.front else {
        return;
    };
    let mut text = Text::new(page);
    text.say(words, ink(theme::INK));
    scrolled(app, buf, room, &text);
}

fn menu(app: &App, buf: &mut Buffer, area: Rect, chosen: Item) {
    fx::dim(buf, 0.72);
    let items = app.menu_items();
    let (w, h) = (38.min(area.width - 2), items.len() as u16 + 4);
    let at = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h.min(area.height)) * 2 / 5,
        width: w,
        height: h.min(area.height),
    };
    clear(buf, at, theme::BG);
    let inside = kit::pane(buf, at, "", "");
    for (i, item) in items.iter().enumerate() {
        let at = row(level(inside, 1, inside.height), i as u16);
        let style = if i == place_of(chosen, &items) {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        line(buf, inset(at, 1), 0, item.words(app), style);
    }
}
