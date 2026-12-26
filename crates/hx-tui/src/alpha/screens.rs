//! Which of the four screens is shown, its one sentence, and how each is drawn.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{
    pick, shown, Account, Pick, Want, FAILED_LAST, FIVE_HOURS, VENDORS, WEEK,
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
const USUAL: &str = "The usual one";
/// The most that a sentence holds of a tool's or the keeper's own words.
const WORDS_CHARS: usize = 120;
const KEEPER: &str = "The keeper";
/// The columns of a row of the accounts: the box with the name, and the used part in words.
const NAME_WIDTH: u16 = 19;
const PART_WIDTH: u16 = 6;
/// How long a bar beside the talk is.
const SIDE_BAR: u16 = 3;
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
        a if a.limits.is_paid => Some("paid extra usage is on"),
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
        (_, Some(Screen::Accounts)) => accounts(app, buf, page),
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
        (Tab::Accounts, _) => accounts(app, buf, page),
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
        let keys = [
            ("↑ ↓", "choose"),
            ("enter", "change it"),
            ("esc", "leave it"),
        ];
        let room = footer(app, buf, area, &keys);
        let room = go_back(app, buf, room, &chosen);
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
        columns(buf, top, SIDE_BAR);
    }
    for (i, account) in used.iter().enumerate() {
        let at = row(area, (first_account + i) as u16);
        if at.is_empty() {
            break;
        }
        let tone = tone_of(account.vendor);
        line(buf, at, 0, &account_name(&account.id), ink(tone));
        match (trouble_of(account), used_now(account, app.now)) {
            (Some(trouble), _) => {
                right(buf, at, 0, &cut(trouble, wide - 15), ink(theme::STOP));
            }
            (None, Some(used)) => {
                usage(buf, at, used, tone, SIDE_BAR);
            }
            _ => {}
        }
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
        keys.extend([("enter", "go on from here"), ("esc", "leave it")]);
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
        keys.push(("esc esc", "go back"));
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
                let has_goal = app.view.goal.is_some();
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
        lines.push(Place::Head(match app.looks {
            true => "Looking for your accounts on this Mac",
            false => "Your accounts",
        }));
    }
    for (i, item) in rows.iter().enumerate() {
        if i == first_add {
            if gap > 0 && !lines.is_empty() {
                lines.push(Place::Air);
            }
            lines.push(Place::Head("Add an account"));
        }
        lines.push(Place::Row(i, item));
    }

    // In a small window the note scrolls and the list keeps half of the room.
    let all = lines.len() as u16;
    let most = room.height.saturating_sub(note.height() + top + 3 * gap);
    let half = (room.height / 2).min(room.height.saturating_sub(top + 1));
    let list = level(room, top + gap, all.min(most.max(half)));
    let is_chosen = |l: &Place| matches!(l, Place::Row(i, _) if *i == chosen);
    let place = lines.iter().position(is_chosen).unwrap_or(0) as u16;
    let skip = (place + 1).saturating_sub(list.height);
    for (y, l) in lines.iter().skip(skip as usize).enumerate() {
        let at = row(list, y as u16);
        if at.is_empty() {
            break;
        }
        match l {
            Place::Air => {}
            Place::Head(words) => {
                line(buf, at, 0, words, ink(theme::FAINT));
                let there: Vec<&Account> = rows.iter().filter_map(AccountRow::there).collect();
                if y == 0 && skip == 0 && has_columns(&there, app.now) {
                    let inside = inset(beside(at), 1);
                    columns(buf, inside, bar_in(inside));
                }
            }
            Place::Row(i, item) => account_row(app, buf, beside(at), item, *i == chosen),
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
        (None, Some(used)) => usage(buf, inside, used, tone, bar_in(inside)),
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

/// How long the bars in the list of accounts are.
fn bar_in(area: Rect) -> u16 {
    if area.width < 64 {
        0
    } else {
        6
    }
}

/// The columns of [`usage`] with bars of this length, each with a gap before it.
fn column_areas(area: Rect, long: u16) -> [Rect; 2] {
    let wide = 1 + long + PART_WIDTH;
    [2, 1].map(|n| {
        column(
            area,
            area.width.saturating_sub(n * wide),
            wide.min(area.width),
        )
    })
}

fn has_columns(all: &[&Account], now: DateTime<Utc>) -> bool {
    let has = |a: &&Account| trouble_of(a).is_none() && matches!(used_now(a, now), Some(Ok(_)));
    all.iter().any(has)
}

/// The words above the columns.
fn columns(buf: &mut Buffer, area: Rect, long: u16) {
    for (at, (_, words)) in column_areas(area, long).into_iter().zip(COLUMNS) {
        right(buf, at, 0, words, ink(theme::FAINT));
    }
}

/// For each limit a bar in the colour of the vendor and the part in words, or one across both
/// columns when it is not known which limit it is. Returns the cells it takes.
fn usage(buf: &mut Buffer, area: Rect, used: Used, tone: Color, long: u16) -> u16 {
    let areas = column_areas(area, long);
    let taken = areas[0].width + areas[1].width;
    let cells: Vec<(Rect, f64)> = match used {
        Ok(used) => {
            let cells = areas.into_iter().zip(used);
            cells.filter_map(|(at, used)| Some((at, used?))).collect()
        }
        Err(used) => vec![(column(area, area.width - taken, taken), used)],
    };
    for (at, used) in cells {
        let part = match used {
            used if used >= 0.9 => ink(theme::STOP),
            used if used >= 0.75 => ink(theme::SIGNAL),
            _ => ink(theme::MUTE),
        };
        right(buf, at, 0, &format!("{:.0} %", used * 100.0), part);
        if long > 0 {
            let bar = column(at, 1, at.width - 1 - PART_WIDTH);
            kit::bar(buf, bar, used, None, tone);
        }
    }
    taken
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

/// What the owner said, to go back to, in the place of the field: the oldest first, as in the talk
/// above it. Returns what is left for the talk.
fn go_back(app: &mut App, buf: &mut Buffer, room: Rect, chosen: &str) -> Rect {
    let is_small = room.height < 16;
    let mut head = Text::new(room);
    head.say("Go back to", bold(theme::INK));
    let words = "The keeper forgets what came after it. Workers go on, and their work stays.";
    if room.height >= 10 {
        head.say(words, ink(theme::FAINT));
    }
    let wide = usize::from(room.width.saturating_sub(2)).max(1);
    let mut lines: Vec<(Line, String)> = Vec::new();
    // Where the chosen one stands among the lines.
    let mut place = (0, 0);
    let prompts = app.prompts();
    let known = prompts.iter().any(|(of, ..)| *of == chosen);
    let chosen = if known { chosen } else { prompts[0].0 };
    for (of, at, words) in prompts.iter().rev() {
        if !is_small && !lines.is_empty() {
            lines.push((Line::default(), String::new()));
        }
        let from = lines.len();
        let is_chosen = *of == chosen;
        let style = match is_chosen {
            true => bold(theme::INK),
            false => ink(theme::MUTE),
        };
        let mut rows = wrap(words.trim(), wide);
        let most = if is_small { 1 } else { 2 };
        if rows.len() > most {
            rows.truncate(most);
            let last = rows.last_mut().expect("a row");
            *last = cut(&format!("{last} …"), wide);
        }
        let mut rows: Vec<Line> = rows.into_iter().map(|r| Line::styled(r, style)).collect();
        if !is_small {
            let when = match at.filter(|_| *of != GOAL) {
                Some(at) => clock(at, app.now),
                None => "The goal".to_string(),
            };
            rows.push(Line::styled(when, ink(theme::FAINT)));
        }
        let mark = if is_chosen { "› " } else { "  " };
        for mut row in marked(mark, bold(theme::INK), rows) {
            if is_chosen {
                row.style = Style::default().bg(theme::SAID);
            }
            lines.push((row, of.to_string()));
        }
        if is_chosen {
            place = (from, lines.len());
        }
    }
    // A rule, the words above the list and a line of air around it; the talk keeps a part.
    let gap = air(room);
    let above = 1 + head.height() + gap;
    let most = room.height.saturating_sub(room.height / 4 + above + gap);
    let high = u16::try_from(lines.len()).unwrap_or(most).min(most).max(1);
    let left = room.height.saturating_sub(above + high + gap);
    let panel = level(room, left, room.height);
    let rule = "─".repeat(usize::from(room.width));
    line(buf, panel, 0, &rule, ink(theme::HAIR));
    head.draw(buf, level(panel, 1, panel.height), 0);
    let list = level(panel, above, high);
    // The chosen one is in the middle, but at the ends of the list.
    let (from, to) = place;
    let shown = usize::from(high);
    let skip = ((from + to) / 2).saturating_sub(shown / 2);
    let skip = skip.min(lines.len().saturating_sub(shown));
    for (y, (row_of, of)) in (0..list.height).zip(lines.into_iter().skip(skip)) {
        let at = row(list, y);
        draw_lines(buf, at, &[row_of]);
        if !of.is_empty() {
            app.places.push((at, At::Prompt(of)));
        }
    }
    level(room, 0, left)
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
