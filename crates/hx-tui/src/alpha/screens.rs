//! Which of the four screens is shown, its one sentence, and how each is drawn.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{pick, shown, Account, Pick, Want, FAILED_LAST, VENDORS};
use hx_adapters::ProviderKind;
use hx_bench::ask::clock;
use hx_bench::services::address;
use hx_core::keeper::{
    in_use, Call, Instrument, InstrumentState, Message, Role, Session, SessionEnd, SessionState,
    Task, TaskState, Who, ENDED, FAILED, GOAL,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::data::View;
use super::{place_of, AccountRow, App, By, Front, KeeperRow, KEEPER_ROWS, LEAVING};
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
    "Switch off paid extra usage in the settings of each account first: hx cannot \
    do that for you.";
const USUAL: &str = "The usual one";
/// The most that a sentence holds of a tool's or the keeper's own words.
const WORDS_CHARS: usize = 120;
const KEEPER: &str = "The keeper";
/// The columns of a row of the accounts: the box with the name, and the used part in words.
const NAME_WIDTH: u16 = 19;
const PART_WIDTH: u16 = 6;
/// What turns beside the sentence while an agent is at work.
const TURNS: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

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
    let waits = is_interrupted(v);
    if let Some(says) = at_work(v) {
        let asks = "The keeper waits for you.";
        return plain(says, if waits { asks } else { "" });
    }
    if let Some(blocked) = no_account(v, now).or_else(|| no_named_account(v)) {
        return blocked;
    }
    if waits {
        let says = "I stopped thinking.".to_string();
        return plain(says, "Tell me how to go on.");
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
        if v.others.iter().any(|a| first.fits(&a.id)) {
            let says = format!("{} is not selected.", account_name(name));
            let asks = "Select it under Accounts, or tell me how to go on.";
            return Some(blocked(says, asks, None));
        }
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

/// The session of the keeper that runs now.
pub(super) fn keeper_at_work(v: &View) -> Option<&Session> {
    let is_it = |s: &&Session| s.role == Role::Keeper && is_live(s);
    v.sessions.iter().rev().find(is_it).filter(|_| v.running)
}

/// The owner stopped the keeper and has not written since.
fn is_interrupted(v: &View) -> bool {
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    let keeper = keeper.filter(|k| k.end == Some(SessionEnd::Interrupted));
    keeper.is_some_and(|k| last_of_owner(v).is_none_or(|at| k.ended_at > Some(at)))
}

/// When the owner last wrote, a message or the goal in other words.
fn last_of_owner(v: &View) -> Option<DateTime<Utc>> {
    let said = last_word(v, Who::Owner).map(|m| m.at);
    said.into_iter().chain(v.goal_at).max()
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

/// The agents that run now on accounts whose box is off.
pub(super) fn on_accounts<'a>(
    v: &'a View,
    boxes: &'a BTreeMap<String, bool>,
) -> impl Iterator<Item = &'a Session> {
    let is_off = |s: &&Session| boxes.get(&s.account) == Some(&false);
    let live = v.sessions.iter().filter(|s| is_live(s) && v.running);
    live.filter(is_off)
}

/// `The keeper and 2 workers are at work with Claude 1.`
fn who_leaves(v: &View, boxes: &BTreeMap<String, bool>) -> String {
    let all: Vec<&Session> = on_accounts(v, boxes).collect();
    let workers = all.iter().filter(|s| s.role == Role::Worker).count();
    let who = match (all.len() > workers, workers) {
        (true, 0) => KEEPER.to_string(),
        (true, n) => format!("{KEEPER} and {}", count(n, "worker")),
        (false, n) => count(n, "worker"),
    };
    let is = if all.len() == 1 { "is" } else { "are" };
    let mut names: Vec<String> = all.iter().map(|s| account_name(&s.account)).collect();
    names.sort();
    names.dedup();
    format!("{who} {is} at work with {}.", names.join(" and "))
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
    let Some(at) = last_of_owner(v) else {
        return false;
    };
    keeper.is_none_or(|k| !is_live(k) && k.started_at < at)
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

/// What only the owner can change about an account.
fn trouble_of(a: &Account) -> Option<&'static str> {
    match a {
        a if !a.signed_in => Some("signed out"),
        a if a.limits.is_paid => Some("paid extra usage is on"),
        _ => None,
    }
}

/// The used part of the fullest limit. A limit that has begun again says nothing about its use.
fn used_now(a: &Account, now: DateTime<Utc>) -> Option<f64> {
    let is_old = a.limits.resets_at.is_some_and(|t| t <= now);
    a.limits.used.filter(|_| !is_old)
}

fn tone_of(vendor: ProviderKind) -> Color {
    match vendor {
        ProviderKind::Claude => theme::CLAUDE,
        ProviderKind::Codex => theme::CHATGPT,
        ProviderKind::Agy => theme::GEMINI,
    }
}

/// The colour of an account by its id.
fn tone_of_id(id: &str) -> Color {
    let tool = id.split('-').next();
    let vendor = VENDORS.into_iter().find(|v| Some(v.as_str()) == tool);
    vendor.map_or(theme::INK, tone_of)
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
        (Front::Back(chosen), _) => go_back(app, buf, page, chosen),
        (Front::Keeper(row, want), _) => keeper(app, buf, page, *row, want.as_ref()),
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
    match app.front {
        Front::Menu(chosen) => {
            let items = app.menu_items();
            let words: Vec<_> = items.iter().map(|item| item.words(app)).collect();
            panel(buf, area, "", &words, place_of(chosen, &items));
        }
        Front::Leaving(chosen) => {
            let who = who_leaves(&app.view, &app.new_boxes());
            let says = format!("{who} What they have done is kept either way.");
            panel(
                buf,
                area,
                &says,
                &LEAVING.map(|l| l.words()),
                chosen as usize,
            );
        }
        _ => {}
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
    let has_cursor = app.front == Front::Nothing;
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
    let is_thinking = keeper_at_work(&app.view).is_some();
    let mut keys = Vec::new();
    if app.rewording.is_some() {
        keys.extend([("enter", "go on from here"), ("esc", "leave it")]);
        keys.push((app.new_line, "new line"));
    } else {
        if is_typing {
            keys.push(("enter", "send"));
        }
        if is_thinking {
            keys.push(("esc", "stop"));
        }
        if is_typing {
            keys.push((app.new_line, "new line"));
        }
        keys.push(("tab", "menu"));
        if !is_thinking {
            keys.push(("esc esc", "go back"));
        }
    }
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
    let mut keys = vec![("tab", "menu")];
    if is_typing {
        keys.splice(0..0, [("enter", "start"), (app.new_line, "new line")]);
    }
    let room = footer(app, buf, page, &keys);
    line(buf, room, 0, "What do you want?", bold(theme::INK));
    let under = level(room, 2, room.height);
    // The first words about a goal are often a paragraph: the box invites one.
    let least = (under.height / 4).min(5);
    let high = field_height(app, under).max(least);
    field(app, buf, level(under, 0, high));
    let mut start = Text::new(page);
    start.say(&app.start, ink(theme::FAINT));
    start.say(&keeper_line(&app.view), ink(theme::FAINT));
    start.draw(buf, level(under, high + 1, under.height), 0);
}

/// How the goal stands, the tasks, and under them all that was said.
fn work(app: &mut App, buf: &mut Buffer, page: Rect, instrument: Option<&str>) {
    let room = write_below(app, buf, page);
    let room = pinned(app, buf, room, instrument);
    let gap = air(room);
    turning(app, buf, room);
    let mut room = say_standing(buf, room, &standing(&app.view, app.now));
    if let Some(result) = last_result(&app.view) {
        let mut text = Text::new(room);
        text.say(&result, ink(theme::MUTE));
        // It is short; only a very small window has no room for it and for what was said.
        let high = text.height().min(room.height / 2);
        text.draw(buf, level(room, 0, high), 0);
        room = level(room, high, room.height);
    }
    let (said, newest) = all_said(app, room);
    let room = level(room, gap, room.height);
    let room = task_list(app, buf, room, gap, newest);
    scrolled(app, buf, room, &said);
}

/// What the keeper and the owner said, the newest first, with the goal at the end. The number is
/// how many lines it takes to see the keeper's newest words whole.
///
/// While the owner puts something in other words, only what stays is shown.
fn all_said(app: &App, area: Rect) -> (Text, u16) {
    let (v, now) = (&app.view, app.now);
    let from = app.rewording.as_ref().map(|r| r.of.as_str());
    let stays = |m: &&Message| from != Some(GOAL) && Some(m.id.as_str()) != from;
    let messages = v.messages.iter().take_while(stays).map(|m| match m.who {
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
        let its = |s: &&Session| s.task.as_ref() == Some(&task.id) && is_live(s);
        let account = app.view.sessions.iter().find(its).map(|s| &s.account);
        let name = account.map(|id| account_name(id)).unwrap_or_default();
        let dot = account.map_or(tone, |id| tone_of_id(id));
        // Who is on it stands at the right, where there is room.
        let name = if area.width < 60 { "" } else { &name };
        let left = area.width - width(name) as u16 - 2 * u16::from(!name.is_empty());
        let first = first_line(&task.text);
        spans(
            buf,
            column(area, 0, left),
            y,
            &[(mark, ink(dot)), (" ", ink(tone)), (first, ink(tone))],
        );
        right(buf, area, y, name, ink(theme::mix(theme::BG, dot, 0.65)));
        y += 1;
    }
    if shown < all.len() && y < area.height {
        let more = format!("  and {} more", all.len() - shown);
        line(buf, area, y, &more, ink(theme::FAINT));
        y += 1;
    }
    level(area, y + gap, area.height)
}

/// One line of the list of accounts.
enum Line<'a> {
    Air,
    Head(&'static str),
    Row(usize, &'a AccountRow),
}

fn accounts(app: &mut App, buf: &mut Buffer, page: Rect) {
    let rows = app.account_rows();
    // Before the first key the first row is chosen, also when others appear above it.
    if app.chosen.id().is_some() {
        let ids: Vec<String> = rows.iter().map(AccountRow::id).collect();
        app.chosen.follow(&ids);
    }
    let chosen = app.chosen.index();
    let mut keys = Vec::new();
    if let AccountRow::There(a) = &rows[chosen] {
        let is_on = app.is_selected(a);
        keys.push(("space", if is_on { "deselect" } else { "select" }));
    }
    match &rows[chosen] {
        AccountRow::There(a) if !app.is_selected(a) || a.signed_in => {
            if app.can_go_on() {
                keys.push(("enter", "next"));
            }
        }
        _ => keys.push(("enter", "sign in")),
    }
    let can_go_back =
        app.at_accounts == Some(By::Owner) && screen_of(&app.view) != Screen::Accounts;
    keys.push(match can_go_back {
        true => ("esc", "back"),
        false => ("tab", "menu"),
    });
    let room = footer(app, buf, page, &keys);
    line(buf, room, 0, "Which accounts may I use?", bold(theme::INK));
    let mut first = Text::new(page);
    first.say(PAID_USAGE, ink(theme::FAINT));
    first.draw(buf, level(room, 1, room.height), 0);
    let top = 1 + first.height();
    let mut note = Text::new(page);
    note.say(ACCESS, ink(theme::FAINT));

    let gap = air(room);
    let mut lines = Vec::new();
    let first_add = rows.len() - VENDORS.len();
    if first_add > 0 || app.looks {
        lines.push(Line::Head(match app.looks {
            true => "Looking for your accounts on this Mac",
            false => "Your accounts",
        }));
    }
    for (i, item) in rows.iter().enumerate() {
        if i == first_add {
            if gap > 0 && !lines.is_empty() {
                lines.push(Line::Air);
            }
            lines.push(Line::Head("Add an account"));
        }
        lines.push(Line::Row(i, item));
    }

    // In a small window the note scrolls and the list keeps half of the room.
    let all = lines.len() as u16;
    let most = room.height.saturating_sub(note.height() + top + 3 * gap);
    let half = (room.height / 2).min(room.height.saturating_sub(top + 1));
    let list = level(room, top + gap, all.min(most.max(half)));
    let is_chosen = |l: &Line| matches!(l, Line::Row(i, _) if *i == chosen);
    let place = lines.iter().position(is_chosen).unwrap_or(0) as u16;
    let skip = (place + 1).saturating_sub(list.height);
    for (y, l) in lines.iter().skip(skip as usize).enumerate() {
        let at = row(list, y as u16);
        if at.is_empty() {
            break;
        }
        match l {
            Line::Air => {}
            Line::Head(words) => {
                line(buf, at, 0, words, ink(theme::FAINT));
            }
            Line::Row(i, item) => account_row(app, buf, beside(at), item, *i == chosen),
        }
    }
    let under = level(room, top + list.height + 2 * gap, room.height);
    scrolled(app, buf, under, &note);
}

fn account_row(app: &App, buf: &mut Buffer, at: Rect, item: &AccountRow, is_chosen: bool) {
    if is_chosen {
        lift(buf, at);
    }
    let inside = inset(at, 1);
    let (mark, name, is_on) = match item {
        AccountRow::There(a) if app.is_selected(a) => ("[x] ", account_name(&a.id), true),
        AccountRow::There(a) => ("[ ] ", account_name(&a.id), false),
        AccountRow::Add(vendor) => (" +  ", shown(*vendor).to_string(), false),
    };
    let tone = match item {
        AccountRow::There(a) => tone_of(a.vendor),
        AccountRow::Add(vendor) => tone_of(*vendor),
    };
    let style = |tone| match (is_chosen, is_on) {
        (true, _) => bold(tone),
        (_, true) => ink(tone),
        _ => ink(theme::mix(theme::BG, tone, 0.6)),
    };
    spans(
        buf,
        inside,
        0,
        &[(mark, style(theme::INK)), (&name, style(tone))],
    );
    let AccountRow::There(account) = item else {
        return;
    };
    let asked = app.asked.get(&account.id);
    let used = used_now(account, app.now);
    let is_asked = asked.is_some_and(|asked| asked.done_at.is_none());
    let taken = match (trouble_of(account), used) {
        (Some(trouble), _) => {
            right(buf, inside, 0, trouble, ink(theme::STOP));
            width(trouble) as u16
        }
        (None, Some(used)) => usage(buf, inside, used, tone),
        (None, None) if is_asked => {
            right(buf, inside, 0, "...", ink(theme::FAINT));
            3
        }
        (None, None) => 0,
    };
    // Between the two: whose it is, or else where it is.
    let place = match account {
        a if !a.signed_in => "",
        a if a.already_here => "on this Mac",
        _ => "connected",
    };
    let whose = asked
        .and_then(|asked| asked.address.as_deref())
        .unwrap_or(place);
    let room = inside.width.saturating_sub(NAME_WIDTH + taken + 2);
    if room >= 8 {
        let at = column(inside, NAME_WIDTH, room);
        line(buf, at, 0, &cut(whose, room as usize), ink(theme::MUTE));
    }
}

/// A bar in the colour of the vendor, and the part in words. Returns the cells it takes.
fn usage(buf: &mut Buffer, area: Rect, used: f64, tone: Color) -> u16 {
    let part = match used {
        used if used >= 0.9 => ink(theme::STOP),
        used if used >= 0.75 => ink(theme::SIGNAL),
        _ => ink(theme::MUTE),
    };
    let words = format!("{:.0} %", used * 100.0);
    right(buf, area, 0, &words, part);
    let long = if area.width < 56 { 0 } else { 12 };
    let at = column(area, area.width - PART_WIDTH - long, long);
    kit::bar(buf, at, used, None, tone);
    PART_WIDTH + long
}

/// `Keeper: Claude, opus, high.`
fn keeper_line(v: &View) -> String {
    let who = match v.keeper.as_deref().and_then(Want::read) {
        None => "any account, with its usual model".to_string(),
        Some(want) => {
            let parts = [Some(who_words(&want)), want.model, want.effort];
            parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
        }
    };
    format!("Keeper: {who}. Tab changes it.")
}

fn who_words(want: &Want) -> String {
    account_name(want.account.as_deref().unwrap_or(want.vendor.as_str()))
}

fn keeper(app: &App, buf: &mut Buffer, page: Rect, chosen: KeeperRow, want: Option<&Want>) {
    let keys = [("← →", "change"), ("enter", "save"), ("esc", "back")];
    let room = footer(app, buf, page, &keys);
    line(buf, room, 0, "Who is the keeper?", bold(theme::INK));
    let mut first = Text::new(page);
    first.say(
        "It talks with you and gives out the work.",
        ink(theme::FAINT),
    );
    first.draw(buf, level(room, 1, room.height), 0);
    let gap = air(room);
    let list = level(room, 1 + first.height() + gap, 3);
    for (y, item) in (0..).zip(KEEPER_ROWS) {
        let at = beside(row(list, y));
        let is_chosen = item == chosen;
        if is_chosen {
            lift(buf, at);
        }
        let (name, value, can_turn) = keeper_row(app, item, want);
        let style = match (is_chosen, can_turn) {
            (_, false) => ink(theme::FAINT),
            (true, _) if item == KeeperRow::Account => bold(who_tone(want)),
            (_, _) if item == KeeperRow::Account => ink(who_tone(want)),
            (true, _) => bold(theme::INK),
            _ => ink(theme::INK),
        };
        let (before, after) = match is_chosen && can_turn {
            true => ("‹ ", " ›"),
            false => ("  ", ""),
        };
        let mark = ink(theme::MUTE);
        let parts = [
            (name, ink(theme::MUTE)),
            (before, mark),
            (&value, style),
            (after, mark),
        ];
        spans(buf, inset(at, 1), 0, &parts);
    }
    let mut note = Text::new(page);
    let words = "While it cannot be used, another account takes over. A keeper that is at work \
        now stays until it ends.";
    note.say(words, ink(theme::FAINT));
    note.draw(
        buf,
        level(room, 4 + first.height() + 2 * gap, room.height),
        0,
    );
}

fn who_tone(want: Option<&Want>) -> Color {
    want.map_or(theme::INK, |want| tone_of(want.vendor))
}

/// The name of a row, what is set in it, and whether it can be something else.
fn keeper_row(app: &App, row: KeeperRow, want: Option<&Want>) -> (&'static str, String, bool) {
    let usual = || USUAL.to_string();
    match (row, want) {
        (KeeperRow::Account, None) => ("Account  ", "Any account".to_string(), true),
        (KeeperRow::Account, Some(want)) => ("Account  ", who_words(want), true),
        (KeeperRow::Model, None) => ("Model    ", usual(), false),
        (KeeperRow::Model, Some(want)) => {
            let its = app.models_of(want).into_iter().flatten();
            let named = its.clone().find(|m| Some(&m.name) == want.model.as_ref());
            let set = named.map(|m| m.shown.clone()).or(want.model.clone());
            let is_asked = !app.models.contains_key(want.vendor.as_str());
            match set {
                None if is_asked => ("Model    ", "One moment".to_string(), false),
                set => ("Model    ", set.unwrap_or_else(usual), its.count() > 0),
            }
        }
        (KeeperRow::Effort, None) => ("Effort   ", usual(), false),
        (KeeperRow::Effort, Some(want)) => {
            let can_turn = !app.efforts(want).is_empty();
            let is_in_the_name = !can_turn && app.models_of(want).is_some();
            let effort = match &want.effort {
                None if is_in_the_name && want.model.is_some() => "As the model says".to_string(),
                effort => effort.clone().unwrap_or_else(usual),
            };
            ("Effort   ", effort, can_turn)
        }
    }
}

/// A row that reaches one cell out on both sides, so that its text lines up with the page.
fn beside(area: Rect) -> Rect {
    Rect {
        x: area.x - 1,
        width: area.width + 2,
        ..area
    }
}

/// Beside the sentence, while the keeper or a worker is at work: the window is alive.
fn turning(app: &App, buf: &mut Buffer, room: Rect) {
    let mut live = app.view.sessions.iter().rev().filter(|s| is_live(s));
    let Some(last) = live
        .next()
        .filter(|_| app.view.running && !app.view.stopped)
    else {
        return;
    };
    let session = keeper_at_work(&app.view).unwrap_or(last);
    let step = app.now.timestamp_millis().unsigned_abs() / 100 % TURNS.len() as u64;
    let at = Rect {
        x: room.x - 2,
        width: 1,
        ..room
    };
    let tone = ink(tone_of_id(&session.account));
    line(buf, at, 0, TURNS[step as usize], tone);
}

/// What the owner said, to go back to.
fn go_back(app: &App, buf: &mut Buffer, page: Rect, chosen: &str) {
    let keys = [("enter", "change it"), ("esc", "leave it")];
    let room = footer(app, buf, page, &keys);
    line(buf, room, 0, "Go back to", bold(theme::INK));
    let mut note = Text::new(page);
    let words = "The keeper forgets what came after it. Workers go on, and their work stays.";
    note.say(words, ink(theme::FAINT));
    note.draw(buf, level(room, 1, room.height), 0);
    let top = 1 + note.height() + air(room);
    let list = level(room, top, room.height);
    let prompts = app.prompts();
    let chosen = prompts.iter().position(|(of, ..)| *of == chosen);
    let chosen = chosen.unwrap_or(0);
    let skip = (chosen + 1).saturating_sub(list.height as usize);
    for (i, (of, at, words)) in prompts.iter().enumerate().skip(skip) {
        let place = row(list, (i - skip) as u16);
        if place.is_empty() {
            break;
        }
        let place = beside(place);
        let style = if i == chosen {
            lift(buf, place);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        let when = match at.filter(|_| *of != GOAL) {
            Some(at) => clock(at, app.now),
            None => "The goal".to_string(),
        };
        let inside = inset(place, 1);
        let parts = [(when.as_str(), ink(theme::FAINT)), ("  ", style)];
        spans(buf, inside, 0, &parts);
        let left = width(&when) as u16 + 2;
        let words = cut(
            first_line(words),
            inside.width.saturating_sub(left) as usize,
        );
        line(buf, column(inside, left, inside.width), 0, &words, style);
    }
}

fn history(app: &App, buf: &mut Buffer, page: Rect, chosen: usize) {
    let room = footer(app, buf, page, &[("enter", "look"), ("esc", "back")]);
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

/// A few entries in front of the screen, with a sentence above them if there is one to say.
fn panel(buf: &mut Buffer, area: Rect, says: &str, items: &[&str], chosen: usize) {
    fx::dim(buf, 0.72);
    let w = 38.min(area.width - 2);
    // The frame and the air beside the words take three columns on each side.
    let mut text = Text::new(Rect {
        width: w - 6,
        ..area
    });
    if !says.is_empty() {
        text.say(says, ink(theme::INK));
        text.say("", ink(theme::INK));
    }
    let h = (items.len() as u16 + text.height() + 4).min(area.height);
    let at = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) * 2 / 5,
        width: w,
        height: h,
    };
    clear(buf, at, theme::BG);
    let inside = kit::pane(buf, at, "", "");
    let inside = level(inside, 1, inside.height);
    let list = text.draw(buf, inset(inside, 1), 0);
    for (i, words) in items.iter().enumerate() {
        let at = row(inside, list.y - inside.y + i as u16);
        let style = if i == chosen {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        line(buf, inset(at, 1), 0, words, style);
    }
}
