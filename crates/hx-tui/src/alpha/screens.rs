//! Which of the four screens is shown, its one sentence, and how each is drawn.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use crossterm::event::KeyCode;
use hx_adapters::accounts::{
    pick, shown, Account, Pick, Want, Window, FAILED_LAST, FIVE_HOURS, LIMIT_REACHED, VENDORS, WEEK,
};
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
use ratatui::text::{Line, Span};

use super::chat::{self, lasted, many, marked};
use super::data::View;
use super::{
    place_of, AccountRow, App, At, By, Front, Item, KeeperRow, Tab, KEEPER_ROWS, LEAVING, TABS,
};
use crate::fx;
use crate::kit::{
    self, bold, clear, column, editor, hint, ink, inset, level, lift, line, paragraph, right, row,
    scrollbar, spans,
};
use crate::text::{clean, count, cut, width, wrap};
use crate::theme;

/// Smallest window that still shows something useful, as for `hx tui`.
const LEAST: (u16, u16) = (40, 12);
/// Text wider than this is hard to read.
const WIDEST: u16 = 72;
/// The sidebar, and the narrowest window that has room for it.
const SIDE: u16 = 38;
const WITH_SIDE: u16 = 104;

const ACCESS: &str = "Agents work under your own user, with full access to this Mac and the \
    network. Nothing asks you first.";
const PAID_USAGE: &str =
    "Switch off paid extra usage in the settings of each account first: hx cannot \
    do that for you.";
const LOOKING: &str = "Looking for accounts on this Mac";
const USUAL: &str = "The usual one";
/// The most that a sentence holds of a tool's or the keeper's own words.
const WORDS_CHARS: usize = 120;
const KEEPER: &str = "The keeper";
/// The columns of a row of the accounts: the box with the name, and a used part.
const NAME_WIDTH: u16 = 19;
const PART_WIDTH: u16 = 7;
/// The list of the accounts beside the chosen one, and the narrowest page with room for both.
const LIST: (u16, u16) = (36, 56);
const WITH_LIST: u16 = 70;
/// The most lines that the list of what the owner said takes: five messages.
const BACK_LINES: u16 = 15;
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

pub(super) fn first_line(text: &str) -> &str {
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

/// `None` while one is in use: the history says the rest.
fn no_instrument(v: &View) -> Option<String> {
    if !in_use(&v.instruments).is_empty() {
        return None;
    }
    let why = v
        .instruments
        .last()
        .map(|o| format!(" {}.", short(first_line(&o.text))));
    let why = why.unwrap_or_default();
    Some(format!("The keeper decides by itself, without one.{why}"))
}

/// One entry of the history, without its name.
pub(super) fn what_was_set(o: &Instrument) -> String {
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
        a if a.limits.is_paid => Some("paid usage on"),
        _ => None,
    }
}

/// The limits that have a column of their own, with the words above it.
const COLUMNS: [(&str, &str); 2] = [(FIVE_HOURS, "5h"), (WEEK, "week")];

/// How much is used, for each column. `Err`: it is not known of which limit that is.
type Used = Result<[Option<f64>; 2], f64>;

fn used_now(a: &Account, now: DateTime<Utc>) -> Option<Used> {
    let known = a.limits.known(now);
    let used = |name: &str| known.iter().find(|(n, _)| *n == name).map(|(_, w)| w.used);
    let columns = COLUMNS.map(|(name, _)| used(name));
    if columns.iter().any(Option::is_some) {
        return Some(Ok(columns));
    }
    a.limits.fullest(now).map(|(_, w)| Err(w.used))
}

/// How full a limit is, as a colour. The number beside it says the same.
fn tone_of_used(used: f64) -> Color {
    match used {
        used if used >= 0.9 => theme::STOP,
        used if used >= 0.75 => theme::SIGNAL,
        _ => theme::ROOM,
    }
}

fn percent(used: f64) -> String {
    format!("{:.0} %", used * 100.0)
}

fn tone_of(vendor: ProviderKind) -> Color {
    match vendor {
        ProviderKind::Claude => theme::CLAUDE,
        ProviderKind::Codex => theme::CHATGPT,
        ProviderKind::Agy => theme::GEMINI,
    }
}

/// The colour of an account by its id.
pub(super) fn tone_of_id(id: &str) -> Color {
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
    app.places.clear();
    let area = buf.area;
    clear(buf, area, theme::BG);
    if area.width < LEAST.0 || area.height < LEAST.1 {
        let text = format!("Needs {} by {}", LEAST.0, LEAST.1);
        line(buf, area, 0, &text, ink(theme::MUTE));
        return fx::finish(buf, app.depth);
    }
    if app.has_parts() {
        parts(app, buf, area);
    } else {
        one_page(app, buf, area);
    }
    match app.front {
        Front::Menu(chosen) => {
            let items = app.menu_items();
            let words: Vec<_> = items.iter().map(|item| item.words()).collect();
            let at = panel(buf, area, "", &words, place_of(chosen, &items));
            // Nothing behind the panel can be pressed.
            app.places = at
                .into_iter()
                .zip(items.into_iter().map(At::Item))
                .collect();
        }
        Front::Leaving(chosen) => {
            let who = who_leaves(&app.view, &app.new_boxes());
            let says = format!("{who} What they have done is kept either way.");
            let words = LEAVING.map(|l| l.words());
            let at = panel(buf, area, &says, &words, chosen as usize);
            app.places = at.into_iter().zip(LEAVING.map(At::Leaving)).collect();
        }
        _ => {}
    }
    fx::finish(buf, app.depth);
}

/// The screens before there is a goal: one question each.
fn one_page(app: &mut App, buf: &mut Buffer, area: Rect) {
    let w = (area.width - 4).min(WIDEST);
    // A large window has air above the text, a small one has none to give.
    let (top, foot) = match area.height {
        0..=29 => (1, 1),
        h => (h / 6, 2),
    };
    let page = column(area, (area.width - w) / 2, w);
    let page = level(page, top, area.height - top - foot);
    match (&app.front, app.screen()) {
        (Front::Keeper(row, want), _) => keeper(app, buf, page, *row, want.as_ref()),
        (_, None) => {
            let words = app.fault.as_deref().unwrap_or_default();
            paragraph(buf, page, 0, 0, words, ink(theme::INK));
        }
        (_, Some(Screen::Accounts)) => {
            let air = u16::from(area.height >= 20);
            let page = level(inset(area, 3), 1, area.height - 2 - air);
            accounts(app, buf, page);
        }
        (_, Some(Screen::Goal)) => goal(app, buf, page),
        // They have parts, and never come here.
        (_, Some(Screen::Talk | Screen::Work)) => {}
    }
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
    let keeper = format!("Keeper: {}. Tab changes it.", keeper_words(&app.view));
    start.say(&keeper, ink(theme::FAINT));
    start.draw(buf, level(under, high + 1, under.height), 0);
}

/// The names of the parts at the top, where the dashboard is, and under them the part in front.
fn parts(app: &mut App, buf: &mut Buffer, area: Rect) {
    let top = row(area, 0);
    let mut x = 2;
    for tab in TABS {
        let mut words = tab.words().to_string();
        let workers = app.view.sessions.iter().filter(|s| s.role == Role::Worker);
        let workers = workers.filter(|s| is_live(s) && app.view.running).count();
        if tab == Tab::Workers && workers > 0 {
            words += &format!(" {workers}");
        }
        let at = column(top, x, width(&words) as u16 + 2);
        let style = if tab == app.tab() {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::FAINT)
        };
        line(buf, inset(at, 1), 0, &words, style);
        app.places.push((at, At::Tab(tab)));
        x += at.width;
    }
    if let Some(port) = app.view.port {
        let (words, tone) = match app.view.page_trouble {
            Some(_) => ("Dashboard is down".to_string(), theme::STOP),
            None => (address(port), theme::CODE),
        };
        let fits = |words: &str| x + width(words) as u16 + 4 <= area.width;
        let words = if fits(&words) {
            words
        } else {
            "Dashboard".to_string()
        };
        let wide = width(&words) as u16;
        if x + wide + 4 <= area.width {
            let at = column(top, area.width - wide - 2, wide);
            line(buf, at, 0, &words, ink(tone));
            app.places.push((at, At::Page(port)));
        }
    }
    let air = u16::from(area.height >= 20);
    let body = level(area, 1 + air, area.height);
    let body = level(body, 0, body.height - air);
    // Lists and settings are read best in a narrow column.
    let page = column(body, 3, (area.width - 6).min(WIDEST));
    match (app.tab(), app.front.clone()) {
        (_, Front::Papers(..)) => papers(app, buf, column(body, 3, area.width - 6)),
        (_, Front::Keeper(row, want)) => keeper(app, buf, page, row, want.as_ref()),
        (Tab::Instruments, Front::History(chosen)) => history(app, buf, page, chosen),
        (Tab::Settings, Front::Settings(chosen)) => settings(app, buf, page, chosen),
        (Tab::Accounts, _) => accounts(app, buf, column(body, 3, area.width - 6)),
        (Tab::Workers, _) => workers(app, buf, body),
        _ => {
            let side = if area.width >= WITH_SIDE { SIDE } else { 0 };
            let main = column(body, 0, area.width - side);
            if side > 0 {
                let at = column(body, area.width - side, side);
                sidebar(app, buf, at);
            }
            talk(app, buf, inset(main, 3), side > 0);
        }
    }
}

/// The talk, how the goal stands, and the field.
fn talk(app: &mut App, buf: &mut Buffer, area: Rect, has_side: bool) {
    if let Front::Back(chosen) = app.front.clone() {
        let keys = [("↑ ↓", "choose"), ("enter", "select"), ("esc", "cancel")];
        let room = footer(app, buf, area, &keys);
        let room = go_back(app, buf, room, chosen.as_deref());
        let room = level(room, 0, room.height.saturating_sub(air(room)));
        return said(app, buf, room);
    }
    if let Front::Sure(of, goes) = app.front.clone() {
        let room = footer(app, buf, area, &[("enter", "confirm"), ("esc", "cancel")]);
        let room = sure(app, buf, room, &of, goes);
        let room = level(room, 0, room.height.saturating_sub(air(room)));
        return said(app, buf, room);
    }
    let keys = keys_of_talk(app);
    let room = footer(app, buf, area, &keys);
    let high = field_height(app, room);
    let at = level(room, room.height - high, high);
    field(app, buf, at);
    let mut room = level(room, 0, room.height - high);
    if let Some(rewording) = &app.rewording {
        let words = chat::going_back(&app.view, &rewording.of, app.now);
        let words = format!("{words} The keeper forgets what came after it.");
        let mut text = Text::new(room);
        text.say(&words, ink(theme::MUTE));
        let high = text.height();
        text.draw(buf, level(room, room.height.saturating_sub(high), high), 0);
        room = level(room, 0, room.height.saturating_sub(high));
    }
    let most = usize::from(room.height / 2).max(1);
    let lines = standing_lines(app, usize::from(room.width), most, has_side);
    let gap = air(room);
    let high = lines.len() as u16;
    let at = level(room, room.height.saturating_sub(high + gap), high);
    draw_lines(buf, at, &lines);
    said(
        app,
        buf,
        level(room, 0, room.height.saturating_sub(high + 2 * gap)),
    );
}

fn said(app: &mut App, buf: &mut Buffer, room: Rect) {
    let lines = app.talk_lines(usize::from(room.width));
    tail(app, buf, room, &lines);
    app.places.push((room, At::Text));
}

/// The end of a text that grows, or as far above it as the owner went.
fn tail(app: &mut App, buf: &mut Buffer, area: Rect, lines: &[Line<'static>]) {
    if let Some(start) = app.kept_place() {
        app.tail.lines = lines.len();
        app.tail.back = lines.len().saturating_sub(start + usize::from(area.height));
    }
    let skip = app.tail.fit(lines.len(), usize::from(area.height));
    app.seen = (area, skip);
    draw_lines(buf, area, &lines[skip..]);
    if let Some((from, to)) = app.marked() {
        mark(buf, area, skip, from, to);
    }
    if app.tail.back > 0 && !area.is_empty() {
        let words = format!(" {} below, end ", count(app.tail.back, "line"));
        let at = level(area, area.height - 1, 1);
        let wide = width(&words) as u16;
        let at = column(at, area.width.saturating_sub(wide), wide);
        lift(buf, at);
        line(buf, at, 0, &words, ink(theme::MUTE));
    }
}

fn draw_lines(buf: &mut Buffer, area: Rect, lines: &[Line<'static>]) {
    for (y, line) in (area.y..area.bottom()).zip(lines) {
        if line.style.bg.is_some() {
            buf.set_style(
                Rect {
                    y,
                    height: 1,
                    ..area
                },
                line.style,
            );
        }
        buf.set_line(area.x, y, line, area.width);
    }
}

/// What the owner marks with the mouse, from one place to another in the lines of the text.
fn mark(buf: &mut Buffer, area: Rect, skip: usize, from: (usize, u16), to: (usize, u16)) {
    for y in 0..area.height {
        let line = skip + usize::from(y);
        for x in 0..area.width {
            if from <= (line, x) && (line, x) <= to {
                buf[(area.x + x, area.y + y)].set_bg(theme::HAIR);
            }
        }
    }
}

/// How the goal stands, in at most `most` lines: the sentence is the last to go. Without a sidebar
/// the tasks and the last result stand here.
fn standing_lines(app: &App, wide: usize, most: usize, has_side: bool) -> Vec<Line<'static>> {
    let v = &app.view;
    let standing = standing(v, app.now);
    let tone = match standing.mood {
        Mood::Blocked => bold(theme::STOP),
        _ => bold(theme::INK),
    };
    let mut words = vec![(standing.says.clone(), tone)];
    if !standing.asks.is_empty() {
        words.push((format!(" {}", standing.asks), ink(theme::MUTE)));
    }
    if let Some(does) = keeper_does(app) {
        words.push((format!(" {does}"), ink(theme::FAINT)));
    }
    let mut lines = match turning(app) {
        Some((turns, tone)) => marked(&format!("{turns} "), ink(tone), flow(&words, wide - 2)),
        None => flow(&words, wide),
    };
    if !has_side {
        let used = v.accounts.iter().filter_map(|a| {
            let (name, w) = a.limits.fullest(app.now)?;
            let of = COLUMNS.iter().find(|(n, _)| *n == name);
            let of = of.map_or(String::new(), |(_, words)| format!(" of {words}"));
            Some(format!(
                "{} {:.0} %{of}",
                account_name(&a.id),
                w.used * 100.0
            ))
        });
        let mut rows: Vec<String> = Vec::new();
        for one in used {
            match rows.last_mut() {
                Some(row) if width(row) + 3 + width(&one) <= wide => *row += &format!("   {one}"),
                _ => rows.push(one),
            }
        }
        let under: Vec<String> = last_result(v).into_iter().chain(rows).collect();
        let left = most.saturating_sub(lines.len() + under.len());
        lines.extend(task_lines(app, wide, left));
        let faint = |words: &String| Line::styled(cut(words, wide), ink(theme::FAINT));
        lines.extend(under.iter().map(faint));
    }
    lines.truncate(most);
    lines
}

/// Since when the keeper is at it, and what that has cost so far.
fn keeper_does(app: &App) -> Option<String> {
    let session = keeper_at_work(&app.view)?;
    let is_worker = |s: &Session| s.role == Role::Worker && is_live(s);
    let words = so_far(app, session);
    Some(match app.view.sessions.iter().any(is_worker) {
        true => format!("The keeper is thinking: {words}"),
        false => words,
    })
}

fn so_far(app: &App, session: &Session) -> String {
    let words = lasted(app.now - session.started_at);
    let tokens = app.streams.of(session).map_or(0, |a| a.tokens.new);
    match tokens {
        0 => words,
        n => format!("{words}, {} tokens", many(n)),
    }
}

/// Words of several styles as lines, broken at spaces.
fn flow(words: &[(String, Style)], wide: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    for (text, style) in words {
        for word in clean(text).split_inclusive(' ') {
            let last = lines.last_mut().expect("a line");
            let is_full = last.width() + width(word.trim_end()) > wide;
            if is_full && last.width() > 0 {
                lines.push(Line::default());
            }
            let last = lines.last_mut().expect("a line");
            let word = if last.width() == 0 {
                word.trim_start()
            } else {
                word
            };
            last.push_span(Span::styled(word.to_string(), *style));
        }
    }
    lines
}

/// The tasks at work, then those that wait.
fn open_tasks(v: &View) -> Vec<&Task> {
    let of = |state| v.tasks.iter().filter(move |t| t.state == state);
    of(TaskState::Running).chain(of(TaskState::Open)).collect()
}

fn worker_of<'a>(v: &'a View, task: &Task) -> Option<&'a Session> {
    let its = |s: &&Session| s.task.as_ref() == Some(&task.id) && is_live(s);
    v.sessions.iter().find(its)
}

/// The mark of a task: at work, waiting, done or stopped.
fn task_mark(v: &View, task: &Task) -> Span<'static> {
    let tone = worker_of(v, task).map(|s| tone_of_id(&s.account));
    match task.state {
        TaskState::Running => Span::styled("● ", ink(tone.unwrap_or(theme::MUTE))),
        TaskState::Open => Span::styled("○ ", ink(theme::FAINT)),
        TaskState::Ended => Span::styled("✓ ", ink(theme::FAINT)),
        TaskState::Stopped => Span::styled("× ", ink(theme::FAINT)),
    }
}

fn task_lines(app: &App, wide: usize, most: usize) -> Vec<Line<'static>> {
    let all = open_tasks(&app.view);
    let shown = if all.len() > most {
        most.saturating_sub(1)
    } else {
        all.len()
    };
    let mut lines = Vec::new();
    for task in &all[..shown] {
        // Who is on it stands at the right, where there is room.
        let session = worker_of(&app.view, task).filter(|_| wide >= 56);
        let name = session
            .map(|s| account_name(&s.account))
            .unwrap_or_default();
        let left = wide - 2 - width(&name) - 2 * usize::from(!name.is_empty());
        let first = cut(first_line(&task.text), left);
        let gap = " ".repeat(wide - 2 - width(&first) - width(&name));
        lines.push(Line::from(vec![
            task_mark(&app.view, task),
            Span::styled(first, ink(theme::MUTE)),
            Span::raw(gap),
            Span::styled(
                name,
                ink(session.map_or(theme::INK, |s| tone_of_id(&s.account))),
            ),
        ]));
    }
    if shown < all.len() && most > 0 {
        let more = format!("  and {} more", all.len() - shown);
        lines.push(Line::styled(more, ink(theme::FAINT)));
    }
    lines
}

/// Beside the talk: who is at work and on what, how much of the accounts is used, the last result.
fn sidebar(app: &mut App, buf: &mut Buffer, area: Rect) {
    for y in area.y..area.bottom() {
        buf[(area.x, y)].set_symbol("│").set_fg(theme::HAIR);
    }
    let area = column(area, 2, area.width - 4);
    let wide = usize::from(area.width);
    let v = &app.view;
    let head = |words: &str| Line::styled(words.to_string(), ink(theme::FAINT));
    let mut lines: Vec<(Line, Option<At>)> = Vec::new();

    lines.push((head("Keeper"), None));
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    let who = match keeper {
        Some(s) => {
            let model = s
                .model
                .as_deref()
                .map(|m| format!(" {m}"))
                .unwrap_or_default();
            let effort = s
                .effort
                .as_deref()
                .map(|e| format!(" {e}"))
                .unwrap_or_default();
            Line::from(vec![
                Span::styled(account_name(&s.account), bold(tone_of_id(&s.account))),
                Span::styled(format!("{model}{effort}"), ink(theme::MUTE)),
            ])
        }
        None => Line::styled("Starts in a moment", ink(theme::MUTE)),
    };
    lines.push((who, None));
    if let Some(session) = keeper_at_work(v) {
        lines.push((Line::styled(so_far(app, session), ink(theme::MUTE)), None));
    }
    lines.push((Line::default(), None));

    // The accounts keep their room, and the workers take what is left.
    let used: Vec<&Account> = v.accounts.iter().collect();
    let result = last_result(v).map(|r| {
        let mut rows = wrap(&r, wide);
        rows.truncate(4);
        rows
    });
    let below = used.len() + 2 + result.as_ref().map_or(0, |r| r.len() + 1);
    let room = usize::from(area.height).saturating_sub(lines.len() + below + 2);
    let tasks = open_tasks(v);
    lines.push((head("Workers"), Some(At::Tab(Tab::Workers))));
    if tasks.is_empty() {
        lines.push((Line::styled("None at work", ink(theme::MUTE)), None));
    }
    let mut left = room;
    for (i, task) in tasks.iter().enumerate() {
        let its = At::Task(task.id.clone());
        let session = worker_of(v, task);
        let high = 1 + usize::from(session.is_some());
        if left <= high && i + 1 < tasks.len() {
            let more = format!("and {} more", tasks.len() - i);
            lines.push((
                Line::styled(more, ink(theme::FAINT)),
                Some(At::Tab(Tab::Workers)),
            ));
            break;
        }
        left = left.saturating_sub(high);
        let first = cut(first_line(&task.text), wide - 2);
        let tone = if session.is_some() {
            theme::INK
        } else {
            theme::MUTE
        };
        let words = Span::styled(first, ink(tone));
        lines.push((
            Line::from(vec![task_mark(v, task), words]),
            Some(its.clone()),
        ));
        if let Some(session) = session {
            let does = chat::doing(v, &app.streams, session);
            let does = does.unwrap_or_else(|| account_name(&session.account));
            let does = format!("  {}", cut(&does, wide - 2));
            lines.push((Line::styled(does, ink(theme::FAINT)), Some(its)));
        }
    }
    lines.push((Line::default(), None));

    lines.push((head("Used"), Some(At::Tab(Tab::Accounts))));
    let first_account = lines.len();
    let has_columns = has_columns(&used, app.now);
    lines.extend(
        used.iter()
            .map(|_| (Line::default(), Some(At::Tab(Tab::Accounts)))),
    );
    if let Some(rows) = result {
        lines.push((Line::default(), None));
        let rows = rows.into_iter();
        lines.extend(rows.map(|r| (Line::styled(r, ink(theme::MUTE)), None)));
    }

    let drawn: Vec<Line> = lines.iter().map(|(l, _)| l.clone()).collect();
    draw_lines(buf, area, &drawn);
    let top = row(area, first_account as u16 - 1);
    if has_columns && !top.is_empty() {
        columns(buf, top);
    }
    for (i, account) in used.iter().enumerate() {
        let at = row(area, (first_account + i) as u16);
        if at.is_empty() {
            break;
        }
        let name = account_name(&account.id);
        line(buf, at, 0, &name, ink(tone_of(account.vendor)));
        usage(app, buf, at, account);
    }
    let places = lines.into_iter().enumerate();
    let places = places.filter_map(|(y, (_, at))| Some((row(area, y as u16), at?)));
    app.places.extend(places);
}

fn keys_of_talk(app: &App) -> Vec<(&'static str, &'static str)> {
    let is_typing = !app.composer.text().trim().is_empty();
    let is_thinking = keeper_at_work(&app.view).is_some();
    let mut keys = Vec::new();
    if app.rewording.is_some() {
        keys.extend([("enter", "go on from here"), ("esc", "cancel")]);
        keys.push((app.new_line, "new line"));
        return keys;
    }
    if is_typing {
        keys.push(("enter", "send"));
    }
    if is_thinking {
        keys.push(("esc", "stop"));
    }
    if is_typing {
        keys.push((app.new_line, "new line"));
    }
    if !is_thinking {
        keys.push(("esc esc", "rewind"));
    }
    keys.push(("tab", "next page"));
    keys.push(match app.shown {
        chat::Shown::Whole => ("ctrl+o", "less"),
        _ => ("ctrl+o", "more"),
    });
    keys
}

/// Every task, and what the worker of the chosen one was asked and does.
fn workers(app: &mut App, buf: &mut Buffer, body: Rect) {
    let area = inset(body, 3);
    let ids = app.follow_tasks();
    let mut keys = vec![("↑ ↓", "choose"), ("page up", "scroll"), ("esc", "back")];
    if ids.is_empty() {
        keys.drain(..2);
    }
    let room = footer(app, buf, area, &keys);
    if ids.is_empty() {
        line(buf, room, 0, "No worker yet.", bold(theme::INK));
        let words = "The keeper starts them when there is work to give out.";
        line(buf, room, 1, words, ink(theme::FAINT));
        return;
    }
    let is_wide = room.width >= 96;
    let (list, right_of) = match is_wide {
        true => (column(room, 0, 38), column(room, 41, room.width)),
        false => {
            let high = (ids.len() as u16).min(room.height / 3).max(1);
            (level(room, 0, high), level(room, high + 1, room.height))
        }
    };
    let chosen = app.task.index();
    let skip = (chosen + 1).saturating_sub(usize::from(list.height));
    for (y, id) in ids
        .iter()
        .skip(skip)
        .take(usize::from(list.height))
        .enumerate()
    {
        let Some(task) = app.view.tasks.iter().find(|t| t.id == *id) else {
            continue;
        };
        let at = beside(row(list, y as u16));
        let is_chosen = y + skip == chosen;
        let style = if is_chosen {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        let inside = inset(at, 1);
        let mark = task_mark(&app.view, task);
        let words = format!("{} {}", task.id, first_line(&task.text));
        spans(buf, inside, 0, &[(&mark.content, mark.style)]);
        let rest = column(inside, 2, inside.width);
        line(buf, rest, 0, &cut(&words, usize::from(rest.width)), style);
        app.places.push((at, At::Task(id.clone())));
    }
    if is_wide {
        for y in room.y..room.bottom() {
            buf[(right_of.x - 2, y)].set_symbol("│").set_fg(theme::HAIR);
        }
    }
    let right_of = match app.view.tasks.iter().find(|t| t.id == ids[chosen]) {
        Some(task) => {
            who_is_on(app, buf, right_of, task);
            level(right_of, 1, right_of.height)
        }
        None => right_of,
    };
    let lines = app.task_lines(&ids[chosen], usize::from(right_of.width));
    tail(app, buf, right_of, &lines);
    app.places.push((right_of, At::Text));
}

/// `Claude 1  opus high  3m 05s, 24.5k tokens` above what a worker does.
fn who_is_on(app: &App, buf: &mut Buffer, area: Rect, task: &Task) {
    let mut its = app.view.sessions.iter().rev();
    let Some(session) = its.find(|s| s.task.as_ref() == Some(&task.id)) else {
        let why = task.why.as_deref().unwrap_or_default();
        let words = match task.state {
            TaskState::Stopped => format!("Stopped before it began. {}", first_line(why)),
            _ => "It waits for an account.".to_string(),
        };
        let words = cut(&words, usize::from(area.width));
        line(buf, area, 0, &words, ink(theme::FAINT));
        return;
    };
    let name = account_name(&session.account);
    let model = [&session.model, &session.effort].into_iter().flatten();
    let model: String = model.map(|m| format!("  {m}")).collect();
    let does = match is_live(session) && app.view.running {
        true => format!("  {}", so_far(app, session)),
        false => String::new(),
    };
    let parts = [
        (name.as_str(), bold(tone_of_id(&session.account))),
        (&model, ink(theme::MUTE)),
        (&does, ink(theme::FAINT)),
    ];
    spans(buf, area, 0, &parts);
}

/// What can be set and done about this goal.
fn settings(app: &mut App, buf: &mut Buffer, page: Rect, chosen: Item) {
    let room = footer(
        app,
        buf,
        page,
        &[("↑ ↓", "choose"), ("enter", "do it"), ("esc", "back")],
    );
    line(buf, room, 0, "Settings", bold(theme::INK));
    let list = level(room, 1 + air(room), room.height);
    let items = app.settings();
    let at = place_of(chosen, &items);
    for (y, item) in (0..).zip(&items) {
        let place = beside(row(list, y));
        if place.is_empty() {
            break;
        }
        let is_chosen = usize::from(y) == at;
        if is_chosen {
            lift(buf, place);
        }
        let style = if is_chosen {
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        let inside = inset(place, 1);
        let words = item.words();
        line(buf, inside, 0, words, style);
        let value = match item {
            Item::Keeper => keeper_words(&app.view),
            Item::Page => app.view.port.map(address).unwrap_or_default(),
            _ => String::new(),
        };
        let left = inside.width.saturating_sub(width(words) as u16 + 3);
        right(
            buf,
            inside,
            0,
            &cut(&value, usize::from(left)),
            ink(theme::FAINT),
        );
        app.places.push((place, At::Item(*item)));
    }
    if let Some(trouble) = &app.view.page_trouble {
        let mut text = Text::new(page);
        text.say(trouble, ink(theme::STOP));
        let under = items.len() as u16 + air(room).max(1);
        text.draw(buf, level(list, under, list.height), 0);
    }
}

/// One line of the list of accounts.
enum Place<'a> {
    Air,
    Head(&'static str),
    Row(usize, &'a AccountRow),
    /// The second line of a row: whose the account is.
    Whose(usize, &'a Account),
}

/// The accounts to choose from, and the chosen one beside them, or under them in a narrow window.
fn accounts(app: &mut App, buf: &mut Buffer, page: Rect) {
    let rows = app.account_rows();
    // Before the first key the first row is chosen, also when others appear above it.
    if app.chosen.id().is_some() {
        let ids: Vec<String> = rows.iter().map(AccountRow::id).collect();
        app.chosen.follow(&ids);
    }
    let chosen = app.chosen.index();
    let has_goal = app.view.goal.is_some();
    let mut keys = Vec::new();
    if let AccountRow::There(a) = &rows[chosen] {
        let is_on = app.is_selected(a);
        keys.push(("space", if is_on { "deselect" } else { "select" }));
    }
    match &rows[chosen] {
        AccountRow::There(a) if !app.is_selected(a) || a.signed_in => {
            if app.can_go_on() {
                keys.push(("enter", if has_goal { "save" } else { "next" }));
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
    // The last one: it is the first to go where there is no room.
    keys.push(("↑ ↓", "choose"));
    let room = footer(app, buf, page, &keys);
    keys_to_press(app, page, &keys);
    let used = line(buf, room, 0, "Which accounts may I use?", bold(theme::INK));
    if has_goal && !app.new_boxes().is_empty() {
        let after = column(room, used + 2, room.width);
        right(buf, after, 0, "Not saved yet", ink(theme::SIGNAL));
    }

    let body = level(room, 1 + air(room), room.height);
    let about = About::new(app, &rows[chosen]);
    if page.width >= WITH_LIST {
        let wide = (page.width * 2 / 5).clamp(LIST.0, LIST.1);
        let lines = list_lines(app, &rows, body.height);
        list(app, buf, column(body, 0, wide), &lines, chosen);
        for y in body.y..body.bottom() {
            let cell = &mut buf[(body.x + wide + 1, y)];
            cell.set_symbol("│").set_fg(theme::HAIR);
        }
        return about.draw(app, buf, column(body, wide + 4, body.width));
    }
    // In a small window the list keeps half of the room, and what is under it scrolls.
    let half = body.height.div_ceil(2);
    let lines = list_lines(app, &rows, half);
    let gap = air(room);
    let least = about.parts(body.width, SHORTEST).len() as u16;
    let high = body.height.saturating_sub(least + gap).max(half);
    let high = high.min(lines.len() as u16);
    list(app, buf, level(body, 0, high), &lines, chosen);
    about.draw(app, buf, level(body, high + gap, body.height));
}

/// What the keys at the foot do can be pressed there too, when they are in sight.
fn keys_to_press(app: &mut App, page: Rect, keys: &[(&str, &str)]) {
    if app.busy.is_some() || app.note.is_some() || app.fault.is_some() {
        return;
    }
    let foot = row(page, page.height - 1);
    let mut x = 0;
    for (key, does) in keys {
        let wide = (width(key) + 1 + width(does)) as u16;
        if x + wide > foot.width {
            continue;
        }
        let code = match *key {
            "space" => Some(KeyCode::Char(' ')),
            "enter" => Some(KeyCode::Enter),
            "esc" => Some(KeyCode::Esc),
            "tab" => Some(KeyCode::Tab),
            _ => None,
        };
        let place = column(foot, x, wide);
        app.places.extend(code.map(|code| (place, At::Key(code))));
        x += wide + 3;
    }
}

/// The list as airy as `high` lines allow: with the address under each name, or beside it.
fn list_lines<'a>(app: &App, rows: &'a [AccountRow], high: u16) -> Vec<Place<'a>> {
    let first_add = rows.len() - VENDORS.len();
    let with = |has_second: bool, has_air: bool| {
        let mut lines = Vec::new();
        if first_add > 0 || app.looks {
            lines.push(Place::Head(match app.looks {
                true => LOOKING,
                false => "Your accounts",
            }));
        }
        for (i, item) in rows.iter().enumerate() {
            if i == first_add {
                if high >= 10 && !lines.is_empty() {
                    lines.push(Place::Air);
                }
                lines.push(Place::Head("Add an account"));
            } else if has_air && 0 < i && i < first_add {
                lines.push(Place::Air);
            }
            lines.push(Place::Row(i, item));
            if let Some(account) = item.there().filter(|_| has_second) {
                lines.push(Place::Whose(i, account));
            }
        }
        lines
    };
    let all = [(true, true), (true, false)].map(|(second, air)| with(second, air));
    let fits = |lines: &Vec<Place>| lines.len() <= usize::from(high);
    all.into_iter()
        .find(fits)
        .unwrap_or_else(|| with(false, false))
}

fn list(app: &mut App, buf: &mut Buffer, area: Rect, lines: &[Place], chosen: usize) {
    let of_row = |l: &Place| match l {
        Place::Row(i, _) | Place::Whose(i, _) => Some(*i),
        _ => None,
    };
    let last = lines.iter().rposition(|l| of_row(l) == Some(chosen));
    let skip = (last.unwrap_or(0) + 1).saturating_sub(usize::from(area.height));
    for (y, l) in lines.iter().enumerate().skip(skip) {
        let at = row(area, (y - skip) as u16);
        if at.is_empty() {
            break;
        }
        let is_chosen = of_row(l) == Some(chosen);
        let place = beside(at);
        if is_chosen {
            lift(buf, place);
        }
        let inside = inset(place, 1);
        match l {
            Place::Air => {}
            Place::Head(words) => {
                line(buf, at, 0, words, ink(theme::FAINT));
                let there = lines.iter().filter_map(|l| match l {
                    Place::Row(_, item) => item.there(),
                    _ => None,
                });
                let there: Vec<&Account> = there.collect();
                if y == 0 && *words != LOOKING && has_columns(&there, app.now) {
                    columns(buf, inside);
                }
            }
            Place::Row(_, item) => {
                let has_second = matches!(lines.get(y + 1), Some(Place::Whose(..)));
                account_row(app, buf, inside, item, is_chosen, has_second);
                if item.there().is_some() {
                    let its_box = column(inside, 0, 3);
                    app.places.push((its_box, At::Box(item.id())));
                }
                app.places.push((place, At::Account(item.id())));
            }
            Place::Whose(_, a) => {
                let (words, tone) = match a.signed_in {
                    true => (whose(app, a), theme::MUTE),
                    false => ("signed out", theme::STOP),
                };
                let tone = match is_chosen || app.is_selected(a) {
                    true => tone,
                    false => theme::mix(theme::BG, tone, 0.6),
                };
                line(buf, column(inside, 4, inside.width), 0, words, ink(tone));
                app.places.push((place, At::Account(a.id.clone())));
            }
        }
    }
}

fn account_row(
    app: &App,
    buf: &mut Buffer,
    at: Rect,
    item: &AccountRow,
    is_chosen: bool,
    has_second: bool,
) {
    let (mark, name, is_on) = match item {
        AccountRow::There(a) if app.is_selected(a) => ("[x] ", account_name(&a.id), true),
        AccountRow::There(a) => ("[ ] ", account_name(&a.id), false),
        AccountRow::Add(vendor) => (" +  ", shown(*vendor).to_string(), true),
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
    let parts = [(mark, style(theme::INK)), (&name, style(tone))];
    spans(buf, at, 0, &parts);
    let AccountRow::There(account) = item else {
        return;
    };
    if has_second {
        // The line under it says so.
        if account.signed_in {
            usage(app, buf, at, account);
        }
        return;
    }
    let taken = usage(app, buf, at, account);
    let left = at.width.saturating_sub(NAME_WIDTH + taken + 2);
    if account.signed_in && left >= 8 {
        let words = cut(whose(app, account), usize::from(left));
        let style = match is_chosen {
            true => ink(theme::MUTE),
            false => style(theme::MUTE),
        };
        line(buf, column(at, NAME_WIDTH, left), 0, &words, style);
    }
}

/// The address of an account, or else where its sign-in is.
fn whose<'a>(app: &'a App, a: &Account) -> &'a str {
    let asked = app.asked.get(&a.id);
    let address = asked.and_then(|asked| asked.address.as_deref());
    address.unwrap_or(match a.already_here {
        true => "on this Mac",
        false => "connected",
    })
}

fn is_being_asked(app: &App, a: &Account) -> bool {
    let asked = app.asked.get(&a.id);
    asked.is_some_and(|asked| asked.done_at.is_none())
}

fn column_areas(area: Rect) -> [Rect; 2] {
    [2, 1].map(|n| {
        let x = area.width.saturating_sub(n * PART_WIDTH);
        column(area, x, PART_WIDTH)
    })
}

fn has_columns(all: &[&Account], now: DateTime<Utc>) -> bool {
    let has = |a: &&Account| trouble_of(a).is_none() && matches!(used_now(a, now), Some(Ok(_)));
    all.iter().any(has)
}

/// The words above the columns of [`usage`].
fn columns(buf: &mut Buffer, area: Rect) {
    for (at, (_, words)) in column_areas(area).into_iter().zip(COLUMNS) {
        right(buf, at, 0, words, ink(theme::FAINT));
    }
}

/// At the right of the row of an account: what is wrong with it, or how much of each limit is used.
/// Returns the cells it takes.
fn usage(app: &App, buf: &mut Buffer, area: Rect, account: &Account) -> u16 {
    if let Some(trouble) = trouble_of(account) {
        return right(buf, area, 0, trouble, ink(theme::STOP));
    }
    match used_now(account, app.now) {
        Some(Ok(used)) => {
            for (at, used) in column_areas(area).into_iter().zip(used) {
                if let Some(used) = used {
                    right(buf, at, 0, &percent(used), ink(tone_of_used(used)));
                }
            }
            2 * PART_WIDTH
        }
        // It stands across both columns: it is not known which of them it is.
        Some(Err(used)) => {
            let part = percent(used);
            let taken = (width("fullest ") + width(&part)) as u16;
            let at = column(area, area.width.saturating_sub(taken), taken);
            let part = (part.as_str(), ink(tone_of_used(used)));
            spans(buf, at, 0, &[("fullest ", ink(theme::FAINT)), part])
        }
        None if is_being_asked(app, account) => right(buf, area, 0, "...", ink(theme::FAINT)),
        None => 0,
    }
}

/// A line of what is said about the chosen account.
enum Part {
    Air,
    Words(String, Style),
    /// At both ends of the line.
    Ends((String, Style), (String, Style)),
    Gauge(f64),
    /// A limit on one line: its name, how much is used, and until when.
    Short(String, f64, String),
}

/// How much room a limit gets: the rows of its gauge, 0 for all of it on one line, and whether
/// there is air between the parts.
type Size = (u16, bool);
const SHORTEST: Size = (0, false);
const SIZES: [Size; 4] = [(2, true), (1, true), (1, false), SHORTEST];

/// All that is known about the chosen account, or what comes with a new one.
struct About {
    head: (String, Style),
    /// Whether it is selected.
    state: &'static str,
    /// Above the limits, and under them.
    first: Vec<(String, Style)>,
    limits: Vec<Limit>,
    last: Vec<(String, Style)>,
}

struct Limit {
    name: String,
    used: f64,
    /// `Starts again at` or `on`, and the time.
    again: Option<(&'static str, String)>,
    /// How long that is from now.
    left: String,
}

impl About {
    fn new(app: &App, item: &AccountRow) -> Self {
        let mut about = match item {
            AccountRow::There(a) => Self::there(app, a),
            AccountRow::Add(vendor) => Self::add(*vendor),
        };
        // Said before hx may use something that it could not use so far.
        if item.there().is_none_or(|a| !app.is_selected(a)) {
            let notes = [PAID_USAGE, ACCESS].map(|n| (n.to_string(), ink(theme::MUTE)));
            about.last.extend(notes);
        }
        about
    }

    fn add(vendor: ProviderKind) -> Self {
        let name = shown(vendor);
        let a = if name.starts_with('A') { "an" } else { "a" };
        let says = [
            format!("Enter opens the sign-in of {name}. hx does not see your password."),
            "You can add several, one for work and one of your own.".to_string(),
        ];
        Self {
            head: (format!("Add {a} {name} account"), bold(tone_of(vendor))),
            state: "",
            first: says.map(|s| (s, ink(theme::INK))).into(),
            limits: Vec::new(),
            last: Vec::new(),
        }
    }

    fn there(app: &App, a: &Account) -> Self {
        let now = app.now;
        let is_on = app.is_selected(a);
        let mut first = Vec::new();
        let stop = ink(theme::STOP);
        if a.signed_in {
            let place = "on this Mac";
            let words = match whose(app, a) {
                address if a.already_here && address != place => format!("{address}, {place}"),
                words => words.to_string(),
            };
            first.push((words, ink(theme::INK)));
        } else {
            let asks = match is_on {
                true => "Signed out. Enter signs in.",
                false => "Signed out. Select it, and Enter signs in.",
            };
            first.push((asks.to_string(), stop));
        }
        if a.signed_in && a.limits.is_paid {
            let says = "Paid extra usage is on. Switch it off in its settings; I check again.";
            first.push((says.to_string(), stop));
        }
        for (model, closed) in &a.limits.closed {
            if closed.until <= now || !a.signed_in {
                continue;
            }
            let of: Vec<&str> = model.split('@').filter(|w| !w.is_empty()).collect();
            let with = match of[..] {
                [] => String::new(),
                _ => format!(" with {}", of.join(", ")),
            };
            let until = clock(closed.until, now);
            let says = match closed.why.as_str() {
                LIMIT_REACHED => format!("Used up{with} until {until}."),
                why => format!("Not used{with} until {until}: {why}."),
            };
            first.push((says, stop));
        }

        let mut limits = a.limits.known(now);
        let place = |name: &str| COLUMNS.iter().position(|(n, _)| *n == name);
        limits.sort_by_key(|(name, _)| place(name).unwrap_or(COLUMNS.len()));
        let mut last = Vec::new();
        if limits.iter().any(|(name, _)| name.is_empty()) {
            let says = "An hx from before noted only this one, and not which limit it is.";
            last.push((says.to_string(), ink(theme::FAINT)));
        }
        if limits.is_empty() && a.signed_in && app.asked.contains_key(&a.id) {
            let says = match is_being_asked(app, a) {
                true => format!("Asking {} how much is used.", shown(a.vendor)),
                false => format!("{} did not say how much is used.", shown(a.vendor)),
            };
            last.push((says, ink(theme::FAINT)));
        }
        let only = BTreeMap::from([(a.id.clone(), false)]);
        if on_accounts(&app.view, &only).next().is_some() {
            last.push((who_leaves(&app.view, &only), ink(theme::MUTE)));
        }
        Self {
            head: (account_name(&a.id), bold(tone_of(a.vendor))),
            state: if is_on { "selected" } else { "not selected" },
            first,
            limits: limits.into_iter().map(|l| Limit::new(l, now)).collect(),
            last,
        }
    }

    fn parts(&self, wide: u16, (rows, has_air): Size) -> Vec<Part> {
        let mut parts = Vec::new();
        let air = |parts: &mut Vec<Part>| {
            if has_air {
                parts.push(Part::Air);
            }
        };
        let say = |parts: &mut Vec<Part>, (words, style): &(String, Style)| {
            let lines = wrap(words, usize::from(wide.min(WIDEST)));
            parts.extend(lines.into_iter().map(|l| Part::Words(l, *style)));
        };
        let state = (self.state.to_string(), ink(theme::FAINT));
        parts.push(Part::Ends(self.head.clone(), state));
        for words in &self.first {
            say(&mut parts, words);
        }
        for limit in &self.limits {
            if rows == 0 {
                let until = limit.again.as_ref().map(|(_, time)| time.clone());
                let until = until.unwrap_or_default();
                parts.push(Part::Short(limit.name.clone(), limit.used, until));
                continue;
            }
            air(&mut parts);
            let name = (limit.name.clone(), ink(theme::INK));
            let part = (percent(limit.used), bold(tone_of_used(limit.used)));
            parts.push(Part::Ends(name, part));
            parts.extend((0..rows).map(|_| Part::Gauge(limit.used)));
            if let Some((starts, time)) = &limit.again {
                let full = format!("{starts} {time}, in {}", limit.left);
                let words = match width(&full) <= usize::from(wide) {
                    true => full,
                    false => format!("{starts} {time}"),
                };
                parts.push(Part::Words(words, ink(theme::FAINT)));
            }
        }
        for words in &self.last {
            air(&mut parts);
            say(&mut parts, words);
        }
        parts
    }

    /// As large as the room allows. What does not fit scrolls.
    fn draw(&self, app: &mut App, buf: &mut Buffer, area: Rect) {
        let mut all = SIZES.into_iter().map(|size| self.parts(area.width, size));
        let fits = |parts: &Vec<Part>| parts.len() <= usize::from(area.height);
        let parts = all.find(fits);
        let parts = parts.unwrap_or_else(|| self.parts(area.width, SHORTEST));
        let skip = app.scroll.fit(parts.len(), area.height);
        for (y, part) in (0..area.height).zip(parts.iter().skip(skip)) {
            draw_part(buf, row(area, y), part);
        }
        let with_gap = Rect {
            width: area.width + 1,
            ..area
        };
        scrollbar(buf, with_gap, skip, parts.len());
    }
}

impl Limit {
    fn new((name, window): (&str, Window), now: DateTime<Utc>) -> Self {
        let left = window.resets_at.map(|at| at - now).unwrap_or_default();
        let again = window.resets_at.map(|at| {
            let at = clock(at, now);
            // Another day stands before the time.
            match at.contains(' ') {
                true => ("Starts again on", at),
                false => ("Starts again at", at),
            }
        });
        Self {
            name: match name {
                FIVE_HOURS => "5 hours".to_string(),
                WEEK => "Week".to_string(),
                "" => "Fullest".to_string(),
                name => clean(name).replace('_', " "),
            },
            used: window.used,
            again,
            left: match left.num_hours() {
                0..=23 => lasted(left),
                hours => count((hours as usize + 12) / 24, "day"),
            },
        }
    }
}

fn draw_part(buf: &mut Buffer, at: Rect, part: &Part) {
    match part {
        Part::Air => {}
        Part::Words(words, style) => {
            line(buf, at, 0, words, *style);
        }
        Part::Ends((name, style), (end, end_style)) => {
            let used = right(buf, at, 0, end, *end_style);
            let left = at.width.saturating_sub(used + 1);
            line(buf, column(at, 0, left), 0, name, *style);
        }
        Part::Gauge(used) => kit::gauge(buf, at, *used, tone_of_used(*used)),
        Part::Short(name, used, until) => {
            line(buf, at, 0, &cut(name, 8), ink(theme::INK));
            let until = match until.as_str() {
                until if until.is_empty() || at.width < 48 => String::new(),
                until => format!("  until {until}"),
            };
            let taken = right(buf, at, 0, &until, ink(theme::FAINT));
            let rest = column(at, 9, at.width.saturating_sub(9 + taken));
            right(buf, rest, 0, &percent(*used), bold(tone_of_used(*used)));
            let long = rest.width.saturating_sub(PART_WIDTH);
            kit::gauge(buf, column(rest, 0, long), *used, tone_of_used(*used));
        }
    }
}

/// `Claude, opus, high`
fn keeper_words(v: &View) -> String {
    match v.keeper.as_deref().and_then(Want::read) {
        None => "any account, with its usual model".to_string(),
        Some(want) => {
            let parts = [Some(who_words(&want)), want.model, want.effort];
            parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
        }
    }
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
fn turning(app: &App) -> Option<(&'static str, Color)> {
    let mut live = app.view.sessions.iter().rev().filter(|s| is_live(s));
    let last = live.next();
    let last = last.filter(|_| app.view.running && !app.view.stopped)?;
    let session = keeper_at_work(&app.view).unwrap_or(last);
    let step = app.now.timestamp_millis().unsigned_abs() / 100 % TURNS.len() as u64;
    Some((TURNS[step as usize], tone_of_id(&session.account)))
}

/// What stands in the place of the field, under a rule. Returns what is left for the talk.
struct Below {
    talk: Rect,
    inside: Rect,
}

fn below(buf: &mut Buffer, room: Rect, high: u16) -> Below {
    let high = (high + 1).min(room.height);
    let at = level(room, room.height - high, high);
    let rule = "─".repeat(usize::from(room.width));
    line(buf, at, 0, &rule, ink(theme::HAIR));
    Below {
        talk: level(room, 0, room.height - high),
        inside: level(at, 1, at.height),
    }
}

/// When it was said, or that it is the goal.
fn when_said(app: &App, of: &str, at: Option<DateTime<Utc>>) -> String {
    match at.filter(|_| of != GOAL) {
        Some(at) => clock(at, app.now),
        None => "The goal".to_string(),
    }
}

/// The words, in at most so many lines.
fn at_most(words: &str, wide: usize, most: usize) -> Vec<String> {
    let mut rows = wrap(words.trim(), wide);
    if rows.len() > most {
        rows.truncate(most);
        let last = rows.last_mut().expect("a row");
        *last = cut(&format!("{last} …"), wide);
    }
    rows
}

/// What the owner said, to go back to: the oldest first, as in the talk above it, and now at the
/// end.
fn go_back(app: &mut App, buf: &mut Buffer, room: Rect, chosen: Option<&str>) -> Rect {
    let is_small = room.height < 16;
    let wide = usize::from(room.width.saturating_sub(2)).max(1);
    let mut lines: Vec<(Line, At)> = Vec::new();
    // Where the chosen one stands among the lines.
    let mut place = (0, 0);
    let prompts = app.prompts();
    let chosen = chosen.filter(|c| prompts.iter().any(|(of, ..)| of == c));
    let said = prompts.iter().rev().map(|p| Some(*p));
    for prompt in said.chain([None]) {
        let of = prompt.map(|(of, ..)| of);
        let is_chosen = of == chosen;
        let style = match is_chosen {
            true => bold(theme::INK),
            false => ink(theme::MUTE),
        };
        let from = lines.len();
        let words = prompt.map_or("(current)", |(_, _, words)| words);
        let rows = at_most(words, wide, if is_small { 1 } else { 2 });
        let mut rows: Vec<Line> = rows.into_iter().map(|r| Line::styled(r, style)).collect();
        if let Some((of, at, _)) = prompt.filter(|_| !is_small) {
            rows.push(Line::styled(when_said(app, of, at), ink(theme::FAINT)));
        }
        let mark = if is_chosen { "› " } else { "  " };
        for mut row in marked(mark, bold(theme::INK), rows) {
            if is_chosen {
                row.style = Style::default().bg(theme::SAID);
            }
            lines.push((row, At::Prompt(of.map(str::to_string))));
        }
        if is_chosen {
            place = (from, lines.len());
        }
        if prompt.is_some() && !is_small {
            lines.push((Line::default(), At::Text));
        }
    }
    let gap = air(room);
    let above = 1 + gap;
    // The talk keeps a part of the room.
    let most = room
        .height
        .saturating_sub(room.height / 4 + 1 + above + gap);
    let most = most.clamp(1, BACK_LINES);
    let high = u16::try_from(lines.len()).unwrap_or(most).min(most);
    let Below { talk, inside } = below(buf, room, above + high + gap);
    line(buf, inside, 0, "Rewind to", bold(theme::INK));
    let list = level(inside, above, high);
    // The chosen one is in the middle, but at the ends of the list.
    let shown = usize::from(high);
    let skip = ((place.0 + place.1) / 2).saturating_sub(shown / 2);
    let skip = skip.min(lines.len().saturating_sub(shown));
    let total = lines.len();
    for (y, (words, at)) in (0..list.height).zip(lines.into_iter().skip(skip)) {
        let place = row(list, y);
        draw_lines(buf, place, &[words]);
        if at != At::Text {
            app.places.push((place, at));
        }
    }
    let with_gap = Rect {
        width: list.width + 1,
        ..list
    };
    scrollbar(buf, with_gap, skip, total);
    talk
}

/// The chosen one once more, and what going back to it does.
fn sure(app: &mut App, buf: &mut Buffer, room: Rect, of: &str, goes: bool) -> Rect {
    let prompts = app.prompts();
    let Some((of, at, words)) = prompts.iter().find(|(id, ..)| *id == of) else {
        return room;
    };
    let wide = usize::from(room.width.saturating_sub(2)).max(1);
    let is_small = room.height < 16;
    let faint = ink(theme::FAINT);
    let mut lines = vec![Line::styled("Rewind", bold(theme::INK))];
    let air = |lines: &mut Vec<Line>| {
        if !is_small {
            lines.push(Line::default());
        }
    };
    air(&mut lines);
    lines.push(Line::styled(
        "To the point before you said this:",
        ink(theme::INK),
    ));
    air(&mut lines);
    let rows = at_most(words, wide, if is_small { 1 } else { 6 });
    let mut rows: Vec<(String, Style)> = rows.into_iter().map(|r| (r, ink(theme::INK))).collect();
    if !is_small {
        rows.push((when_said(app, of, *at), faint));
    }
    for (words, style) in rows {
        let bar = Span::styled("▎ ", ink(theme::GHOST));
        lines.push(Line::from(vec![bar, Span::styled(words, style)]));
    }
    air(&mut lines);
    let does =
        "It comes back into the field. When you send it, the keeper forgets what came after \
                it. Workers go on, and their work stays.";
    if room.height >= 12 {
        let rows = wrap(does, usize::from(room.width).max(1));
        lines.extend(rows.into_iter().map(|r| Line::styled(r, faint)));
        air(&mut lines);
    }
    let first = lines.len();
    for (words, is_chosen) in [
        ("1. Rewind to this message", goes),
        ("2. Never mind", !goes),
    ] {
        let (mark, style) = match is_chosen {
            true => ("› ", bold(theme::INK)),
            false => ("  ", ink(theme::MUTE)),
        };
        lines.push(Line::styled(format!("{mark}{words}"), style));
    }
    air(&mut lines);
    let Below { talk, inside } = below(buf, room, lines.len() as u16);
    // In a window that is too low the choice stays in sight.
    let skip = lines.len().saturating_sub(usize::from(inside.height));
    draw_lines(buf, inside, &lines[skip..]);
    for (y, goes) in [(first, true), (first + 1, false)] {
        if let Some(y) = y.checked_sub(skip) {
            app.places.push((row(inside, y as u16), At::Sure(goes)));
        }
    }
    talk
}

fn history(app: &App, buf: &mut Buffer, page: Rect, chosen: usize) {
    let mut keys = vec![("↑ ↓", "choose"), ("enter", "look"), ("esc", "back")];
    match app.view.instruments.len() {
        0 => drop(keys.drain(..2)),
        1 => drop(keys.remove(0)),
        _ => {}
    }
    let room = footer(app, buf, page, &keys);
    let title = app.instruments_word();
    line(buf, room, 0, title, bold(theme::INK));
    let mut now = Text::new(page);
    if let Some(words) = no_instrument(&app.view) {
        now.say(&words, ink(theme::FAINT));
    }
    now.draw(buf, level(room, 1, room.height), 0);
    let list = level(room, 1 + now.height() + air(room), room.height);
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

/// A few entries in front of the screen, with a sentence above them if there is one to say. Returns
/// where each entry is.
fn panel(buf: &mut Buffer, area: Rect, says: &str, items: &[&str], chosen: usize) -> Vec<Rect> {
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
    let mut places = Vec::new();
    for (i, words) in items.iter().enumerate() {
        let at = row(inside, list.y - inside.y + i as u16);
        let style = if i == chosen {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        line(buf, inset(at, 1), 0, words, style);
        places.push(at);
    }
    places
}
