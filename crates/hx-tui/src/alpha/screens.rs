//! Which of the screens is shown, its one sentence, and how each is drawn.

use std::collections::BTreeMap;
use std::slice::from_ref;

use chrono::{DateTime, Utc};
use hx_adapters::accounts::{percent_left, pick, place, shown, usual_effort, Account, Pick, Want};
use hx_adapters::accounts::{
    BILLED, FAILED_LAST, LIMIT_REACHED, NO_NUMBER, PLAN_ENDS, STOPPED_EARLY, VENDORS,
};
use hx_adapters::ProviderKind;
use hx_bench::ask::{ago, clock};
use hx_bench::services::address;
use hx_bench::versions::Changes;
use hx_core::keeper::{
    in_use, Call, Instrument, InstrumentState, Message, Role, Session, SessionEnd, SessionState,
    Task, TaskState, Who, ENDED, FAILED, GOAL, START,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::bar::{self, Page};
use super::chat::{self, lasted, many, marked};
use super::data::{Service, View};
use super::prose::prose;
use super::tiles;
use super::{
    place_of, App, At, Between, Command, Front, Item, KeeperRow, Tab, GOAL_WORD, KEEPER_ROWS,
    START_WORD,
};
use crate::fx;
use crate::kit::{
    self, bold, clear, column, editor, hint, ink, inset, level, lift, line, paragraph, right, row,
    scrollbar, spans,
};
use crate::text::{clean, count, cut, cut_start, fold, width, wrap};
use crate::theme;

/// Smallest window that still shows something useful, as for `hx tui`.
const LEAST: (u16, u16) = (40, 12);
/// Text wider than this is hard to read.
const WIDEST: u16 = 72;
/// The sidebar, and the narrowest window that has room for it.
pub(super) const SIDE: u16 = 39;
pub(super) const WITH_SIDE: u16 = 104;
/// The most that the goal takes beside the talk about it.
const WIDEST_GOAL: u16 = 64;

const USUAL: &str = "The usual one";
const YOUR_TURN: &str = "It is your turn.";
/// The place of the goal while there is none yet.
const NO_GOAL_YET: &str = "It takes shape here while we talk.";
/// The most that a sentence holds of a tool's or the keeper's own words.
const WORDS_CHARS: usize = 120;
/// The most lines that the list of what the owner said takes: five messages.
const BACK_LINES: u16 = 15;
/// What turns beside the sentence while an agent is at work.
const TURNS: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Accounts,
    /// The chat before the first words.
    Start,
    Talk,
    Work,
}

pub fn screen_of(v: &View) -> Screen {
    if v.goal.is_none() && !v.accounts.iter().any(|a| a.signed_in) {
        Screen::Accounts
    } else if v.goal.is_none() {
        Screen::Start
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
    /// The keeper is out. What is typed is not sent before there is one.
    PickKeeper,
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
    /// The version that it names.
    names: Option<Between>,
}

const AN_INSTRUMENT: &str = "An instrument is at work.";

/// The first row of the table in the specification that applies.
pub(super) fn standing(v: &View, now: DateTime<Utc>) -> Standing {
    if v.stopped {
        let says = "Stopped.".to_string();
        return blocked(says, "Enter goes on.", Some(Offers::GoOn));
    }
    if let Some(trouble) = &v.trouble {
        return blocked(trouble.clone(), "", None);
    }
    if v.is_finishing {
        let says = at_work(v).unwrap_or_else(|| match v.has_call() {
            true => AN_INSTRUMENT.to_string(),
            false => "The work is done.".to_string(),
        });
        return plain(says, "Nothing new starts, and then I stop.");
    }
    if let Some(blocked) = keeper_out(v, now) {
        return blocked;
    }
    if v.is_owners_turn {
        return your_turn(v);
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
    if v.is_draft {
        return your_turn(v);
    }
    match given(v) {
        Some((of, place)) => Standing {
            names: Some(of),
            ..plain(format!("It is {place}."), "")
        },
        None => plain("No agent is at work.".to_string(), "Tell me how to go on."),
    }
}

/// The keeper waits for the owner to write, in a talk about the goal.
fn your_turn(v: &View) -> Standing {
    let asks = match v.running && v.has_call() {
        _ if v.is_just_opened() => "Tell me what should change.",
        true => "An instrument is still at work.",
        false => "",
    };
    plain(YOUR_TURN.to_string(), asks)
}

fn plain(says: String, asks: &'static str) -> Standing {
    Standing {
        says,
        asks,
        mood: Mood::Plain,
        offers: None,
        names: None,
    }
}

fn blocked(says: String, asks: &'static str, offers: Option<Offers>) -> Standing {
    Standing {
        says,
        asks,
        mood: Mood::Blocked,
        offers,
        names: None,
    }
}

/// Why the keeper that was picked cannot serve. Nobody else answers in its place. One that is at work
/// can still be spoken to.
pub(super) fn keeper_out(v: &View, now: DateTime<Utc>) -> Option<Standing> {
    let want = v.keeper.as_deref().and_then(Want::read)?;
    if v.accounts.is_empty() || keeper_at_work(v).is_some() {
        return None;
    }
    let who = who_words(v, &want);
    let picked = pick(&v.accounts, &BTreeMap::new(), Some(&want), now);
    let (why, asks) = if !want.can_be_met(&v.accounts) {
        let asks = "Enter picks another keeper. Or bring it back under Accounts.";
        (out_of_reach(v, &want).says, asks)
    } else {
        let Pick::Wait { until, why } = &picked else {
            return None;
        };
        let at = clock((*until)?, now);
        let billed = about_billing(v, Some(&want), &picked, now);
        let why = match why.as_str() {
            _ if billed.is_some() => billed.unwrap_or_default(),
            LIMIT_REACHED => format!("{who} is used up until {at}."),
            why => format!("I try again at {at}: {why}."),
        };
        let asks = match is_only_asked(&picked) {
            true => "Enter picks another keeper.",
            false => "Enter picks another keeper. Or wait, and I go on then.",
        };
        (why, asks)
    };
    let name = want.model.as_deref().map_or(who, clean);
    let says = format!("{name} is not available as the keeper. {why}");
    Some(blocked(says, asks, Some(Offers::PickKeeper)))
}

/// Why no account can start a session. While one can, the list of the accounts tells the rest.
fn no_account(v: &View, now: DateTime<Utc>) -> Option<Standing> {
    if v.accounts.is_empty() {
        let says = "No account is on.".to_string();
        let asks = "Turn one on, or add one, under Accounts.";
        return Some(blocked(says, asks, None));
    }
    let picked = pick(&v.accounts, &BTreeMap::new(), None, now);
    let Pick::Wait { until, .. } = picked else {
        return None;
    };
    let all: Vec<&Account> = v.accounts.iter().collect();
    if let Some(blocked) = for_the_owner(&all) {
        return Some(blocked);
    }
    if let Some(says) = about_billing(v, None, &picked, now) {
        let asks = if is_only_asked(&picked) {
            ""
        } else {
            "I go on then."
        };
        return Some(blocked(says, asks, None));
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

/// Why the account that opens first waits, when that is about usage that is billed.
fn about_billing(
    v: &View,
    want: Option<&Want>,
    picked: &Pick,
    now: DateTime<Utc>,
) -> Option<String> {
    let Pick::Wait { until, why } = picked else {
        return None;
    };
    let is_it = |a: &&Account| pick(from_ref(*a), &BTreeMap::new(), want, now) == *picked;
    let account = v.accounts.iter().find(is_it)?;
    let name = name_of(account);
    let at = clock((*until)?, now);
    Some(match why.as_str() {
        STOPPED_EARLY => format!("{name} stopped{}", until_when(account, &at, now)),
        NO_NUMBER => format!(
            "Paid usage is on for {name}, and it does not say how much is left. I ask again at {at}."
        ),
        BILLED => format!("{name} was billed beyond the plan, so I stopped it until {at}."),
        _ => return None,
    })
}

/// Whether the tool is only asked again then, and may give no number again.
fn is_only_asked(picked: &Pick) -> bool {
    matches!(picked, Pick::Wait { why, .. } if why == NO_NUMBER)
}

/// What comes after "stopped" for an account that hx uses only inside its plan. That nothing is billed
/// is not said where more was used than hx wanted.
pub(super) fn until_when(a: &Account, at: &str, now: DateTime<Utc>) -> String {
    let mut closed = a.limits.closed.values();
    let was_billed = closed.any(|c| c.why == BILLED && c.until > now);
    let is_over = a.limits.fullest(now);
    let is_over = is_over.is_some_and(|(_, w)| percent_left(w.used) == 0);
    if was_billed || is_over {
        return format!(" until {at}: paid usage is on.");
    }
    let left = percent_left(PLAN_ENDS);
    format!(" at {left} % left until {at}, so that nothing is billed.")
}

/// What only the owner can change about these accounts.
fn for_the_owner(all: &[&Account]) -> Option<Standing> {
    let out = all.iter().find(|a| !a.signed_in)?;
    let says = format!("{} is signed out.", name_of(out));
    let sign_in = Offers::SignIn(out.id.clone());
    Some(blocked(says, "Enter signs in.", Some(sign_in)))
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
    Some(out_of_reach(v, first))
}

/// What only the owner can change about the accounts that are asked for.
fn out_of_reach(v: &View, want: &Want) -> Standing {
    let named = v.accounts.iter().filter(|a| want.fits(&a.id));
    for_the_owner(&named.collect::<Vec<_>>()).unwrap_or_else(|| {
        let name = who_words(v, want);
        // One that is being removed cannot be turned on.
        let mut others = v.others.iter().filter(|a| a.removal.is_none());
        if others.any(|a| want.fits(&a.id)) {
            let asks = "Turn it on under Accounts, or tell me how to go on.";
            return blocked(format!("{name} is off."), asks, None);
        }
        let says = format!("{name} is not connected.");
        blocked(says, "Tell me how to go on.", None)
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

/// The session of the keeper that thinks now. One that waits for the owner does not.
pub(super) fn keeper_at_work(v: &View) -> Option<&Session> {
    let is_it = |s: &&Session| s.role == Role::Keeper && is_live(s);
    let live = v.sessions.iter().rev().find(is_it);
    live.filter(|_| v.running && !v.is_owners_turn)
}

/// The owner stopped the keeper and has not written since.
fn is_interrupted(v: &View) -> bool {
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    let keeper = keeper.filter(|k| k.end == Some(SessionEnd::Interrupted));
    keeper.is_some_and(|k| last_of_owner(v).is_none_or(|at| k.ended_at > Some(at)))
}

/// When the owner last wrote: a message, the goal in other words, `/start` or `/goal`.
fn last_of_owner(v: &View) -> Option<DateTime<Utc>> {
    let said = last_word(v, Who::Owner).map(|m| m.at);
    let turn = v.turns.last().map(|turn| turn.at);
    said.into_iter().chain(v.goal_at).chain(turn).max()
}

/// What goes on by itself while no agent runs. `None` when nothing is left to do.
fn what_comes(v: &View, now: DateTime<Utc>) -> Option<String> {
    // In a talk nothing comes of it.
    if v.running && !v.is_draft && v.has_call() {
        return Some(AN_INSTRUMENT.to_string());
    }
    if v.running && is_all_done(v, now) {
        return None;
    }
    Some(match next_time(v, now).filter(|_| v.running) {
        Some(at) => format!("I go on at {}.", clock(at, now)),
        None => "I go on in a moment.".to_string(),
    })
}

/// `Keeper and 2 workers`, when agents of this goal are at work with this account.
pub(super) fn who_with(v: &View, id: &str) -> Option<String> {
    let live = v.sessions.iter().filter(|s| is_live(s) && v.running);
    let all: Vec<&Session> = live.filter(|s| s.account == id).collect();
    let workers = all.iter().filter(|s| s.role == Role::Worker).count();
    match (all.len() > workers, workers) {
        (false, 0) => None,
        (true, 0) => Some("Keeper".to_string()),
        (true, n) => Some(format!("Keeper and {}", count(n, "worker"))),
        (false, n) => Some(count(n, "worker")),
    }
}

pub(super) fn is_live(s: &Session) -> bool {
    s.state == SessionState::Started
}

fn last_word(v: &View, who: Who) -> Option<&Message> {
    v.messages.iter().rev().find(|m| m.who == who)
}

/// `Last result, t3.2: 41 of 44 checks pass`, word for word: hx does not know what it means. A call
/// that was given no version is not shown.
fn last_result(v: &View) -> Option<(Between, String)> {
    let by_itself = |c: &&Call| {
        let end = c.end.as_deref();
        end.is_some_and(|end| end == ENDED || end.starts_with(FAILED))
    };
    let of_versions = v.calls.iter().filter(|c| c.version.is_some());
    let last = of_versions.filter(by_itself).max_by_key(|c| c.ended_at)?;
    let version = last.version.as_deref()?;
    let words = format!("Last result, {version}: {}", last.result());
    Some((since_start(version), words))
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

fn since_start(version: &str) -> Between {
    Between {
        since: START.to_string(),
        version: version.to_string(),
    }
}

/// The version that the keeper gave last, and where it is.
pub(super) fn given(v: &View) -> Option<(Between, String)> {
    let given = v.messages.iter().rev().find(|m| m.result.is_some())?;
    let of = since_start(given.result.as_deref()?);
    if let Some(branch) = &given.branch {
        return Some((of, format!("on branch {branch}")));
    }
    let folder = given.folder.as_ref()?.file_name()?.to_string_lossy();
    Some((of, format!("in the folder {folder}")))
}

/// `None` while one is in use: the history says the rest.
fn no_instrument(v: &View) -> Option<String> {
    if !in_use(&v.instruments).is_empty() {
        return None;
    }
    let why = short(first_line(&v.instruments.last()?.text));
    Some(format!("The keeper decides by itself, without one. {why}."))
}

/// The services that run now beside the page, those that are down first.
fn watched(v: &View) -> Vec<&Service> {
    if v.stopped || !v.running {
        return Vec::new();
    }
    let mut all: Vec<&Service> = v.services.iter().collect();
    all.sort_by_key(|s| s.trouble.is_none());
    all
}

/// `Watching  queue is down, feed and 2 more`, and whether one is down. `None`: there is none.
fn watching(v: &View, wide: usize, tone: Color) -> Option<(Line<'static>, bool)> {
    let all = watched(v);
    let is_down = all.first()?.trouble.is_some();
    let head = "Watching  ";
    let room = wide.saturating_sub(width(head));
    let state = |s: &Service| s.trouble.as_ref().map_or("", |_| " is down");
    let rest = |n: usize| match all.len() - n {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let long = |n: usize| {
        let names = all[..n].iter().map(|s| width(&s.name) + width(state(s)));
        names.sum::<usize>() + 2 * (n - 1) + width(&rest(n))
    };
    let shown = (1..=all.len()).rev().find(|n| long(*n) <= room);
    let shown = shown.unwrap_or(1);
    let mut line = Line::styled(head, ink(theme::FAINT));
    for (i, s) in all[..shown].iter().enumerate() {
        if i > 0 {
            line.push_span(Span::styled(", ", ink(tone)));
        }
        // Only a name that is alone there can be too long.
        let left = (room + width(&s.name)).saturating_sub(long(shown));
        let words = format!("{}{}", cut(&s.name, left), state(s));
        let tone = s.trouble.as_ref().map_or(tone, |_| theme::STOP);
        line.push_span(Span::styled(words, ink(tone)));
    }
    line.push_span(Span::styled(rest(shown), ink(tone)));
    Some((line, is_down))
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
    let name = v.name_of(id);
    Some(format!("The last session of {name} failed: {words}."))
}

/// The owner has written since the keeper last started, and it is not at work.
fn is_owner_waiting(v: &View) -> bool {
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    let Some(at) = last_of_owner(v) else {
        return false;
    };
    // In a talk one keeper hears many words, and says which.
    let last = last_word(v, Who::Owner).map(|m| &m.id);
    let is_since = |k: &Session| v.turns.last().is_none_or(|turn| turn.at <= k.started_at);
    let has_heard = |k: &Session| is_since(k) && last.is_some_and(|last| k.seen.contains(last));
    keeper.is_none_or(|k| !is_live(k) && k.started_at < at && !has_heard(k))
}

/// The keeper was the last to end, had dealt with all, and left nothing that would start it again.
fn is_all_done(v: &View, now: DateTime<Utc>) -> bool {
    let is_unfinished = |t: &Task| matches!(t.state, TaskState::Open | TaskState::Running);
    let last = v.sessions.iter().max_by_key(|s| s.ended_at);
    let is_at_rest = last.is_some_and(|s| {
        let asked = s.wake_at.is_some_and(|at| at > now);
        s.role == Role::Keeper && s.is_whole() && !asked
    });
    is_at_rest && !v.tasks.iter().any(is_unfinished) && !is_owner_waiting(v)
}

/// When the next thing happens by itself: the keeper asked for a time, or an account opens again.
fn next_time(v: &View, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let keeper = v.sessions.iter().rev().find(|s| s.role == Role::Keeper);
    // What was planned before a `/start` or a `/goal` does not come any more.
    let asked = keeper.filter(|k| k.started_at >= v.since);
    let asked = asked.and_then(|k| k.wake_at);
    let limits = v.accounts.iter().flat_map(|a| a.limits.closed.values());
    let opens = limits.map(|c| c.until);
    // A task can wait for an account that is closed as a whole, before its vendor bills.
    let open = v.tasks.iter().filter(|t| t.state == TaskState::Open);
    let wants = open.filter_map(|t| Want::read(t.model.as_deref()?));
    let waits =
        wants.filter_map(
            |want| match pick(&v.accounts, &BTreeMap::new(), Some(&want), now) {
                Pick::Wait { until, .. } => until,
                _ => None,
            },
        );
    let opens = opens.chain(waits);
    asked.into_iter().chain(opens).filter(|t| *t > now).min()
}

impl View {
    /// What the owner reads for this id: `ChatGPT work`, or its number when it has no name or is gone.
    pub(super) fn name_of(&self, id: &str) -> String {
        let mut all = self.accounts.iter().chain(&self.others);
        all.find(|a| a.id == id)
            .map_or_else(|| numbered(id), name_of)
    }
}

pub(super) fn name_of(a: &Account) -> String {
    a.full_name().unwrap_or_else(|| numbered(&a.id))
}

/// `codex-1` is ChatGPT 1.
pub(super) fn numbered(id: &str) -> String {
    let (tool, number) = id.split_once('-').unwrap_or((id, ""));
    let vendor = VENDORS.into_iter().find(|v| v.as_str() == tool);
    let name = vendor.map_or(tool, |v| shown(v));
    format!("{name} {number}").trim_end().to_string()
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
    if let Front::Menu(chosen) = app.front {
        let items = app.menu_items();
        let words: Vec<_> = items.iter().map(|item| item.words()).collect();
        let at = panel(buf, area, &words, place_of(chosen, &items));
        // Nothing behind the panel can be pressed.
        app.places = at
            .into_iter()
            .zip(items.into_iter().map(At::Item))
            .collect();
    }
    fx::finish(buf, app.depth);
}

/// The screens before an account can be used: one question each.
fn one_page(app: &mut App, buf: &mut Buffer, area: Rect) {
    let w = (area.width - 4).min(WIDEST);
    // A large window has air above the text, a small one has none to give.
    let (top, foot) = match area.height {
        0..=29 => (1, 1),
        h => (h / 6, 2),
    };
    let page = column(area, (area.width - w) / 2, w);
    let page = level(page, top, area.height - top - foot);
    match app.screen() {
        None => {
            let words = app.fault.as_deref().unwrap_or_default();
            paragraph(buf, page, 0, 0, words, ink(theme::INK));
        }
        Some(Screen::Accounts) => tiles::accounts(app, buf, area),
        // They have parts, and never come here.
        Some(Screen::Start | Screen::Talk | Screen::Work) => {}
    }
}

/// The last line of a page: what just happened, else what the keys do. A long message grows
/// upward. Returns the room above.
fn footer(app: &App, buf: &mut Buffer, page: Rect, keys: &[(&str, &str)]) -> Rect {
    let words = app.busy.as_deref();
    let words = words.or(app.note.as_deref()).or(app.fault.as_deref());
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

/// The files that fit what is typed after an `@`, in the lines above the field.
fn names(app: &mut App, buf: &mut Buffer, room: Rect) {
    app.names.cut_to(usize::from(room.height));
    let high = app.names.fit.len() as u16;
    if high == 0 {
        return;
    }
    let at = over(app, buf, room, high);
    for (y, name) in (0..).zip(&app.names.fit) {
        let at = row(at, y);
        let style = if app.names.chosen.id() == Some(name) {
            lift(buf, at);
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        let text = inset(at, 2);
        line(
            buf,
            text,
            0,
            &cut_start(name, usize::from(text.width)),
            style,
        );
        // Before the talk that they cover.
        app.places.insert(0, (at, At::Name(name.clone())));
    }
}

/// What the keys do while files are offered.
const KEYS_OF_NAMES: [(&str, &str); 3] = [("↑ ↓", "choose"), ("enter", "select"), ("esc", "close")];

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
fn scrolled(app: &mut App, buf: &mut Buffer, area: Rect, lines: &[Line<'static>]) {
    let at = app.scroll.fit(lines.len(), area.height);
    draw_lines(buf, area, &lines[at..]);
    let with_gap = Rect {
        width: area.width + 1,
        ..area
    };
    scrollbar(buf, with_gap, at, lines.len());
}

/// The parts as tabs at the top, and under them the one in front.
fn parts(app: &mut App, buf: &mut Buffer, area: Rect) {
    let is_read = matches!(app.front, Front::Changes(..) | Front::Goal(_));
    let has_side = app.tab() == Tab::Chat && area.width >= WITH_SIDE && !is_read;
    // A goal that takes shape is read there, and nothing else stands in that place.
    let is_talk = app.view.goal.is_none() || app.view.is_draft;
    let side = match (has_side, is_talk) {
        (false, _) => 0,
        (_, true) => (area.width * 2 / 5).clamp(SIDE, WIDEST_GOAL),
        _ => SIDE,
    };
    let names_tab = bar::draw(app, buf, area, side);
    let above = level(area, 0, area.height - u16::from(area.height >= 20));
    let body = level(above, bar::end(area), above.height);
    // Lists and settings are read best in a narrow column.
    let page = column(body, 3, (area.width - 6).min(WIDEST));
    match (app.tab(), app.front.clone()) {
        (_, Front::Papers(..)) => papers(app, buf, column(body, 3, area.width - 6)),
        (_, Front::Changes(..)) => changes(app, buf, column(body, 3, area.width - 6)),
        (_, Front::Goal(_)) => whole_goal(app, buf, page),
        (_, Front::Keeper(row, want)) => keeper(app, buf, page, row, want.as_ref()),
        (_, Front::History(chosen)) => history(app, buf, page, chosen),
        (Tab::Settings, Front::Settings(chosen)) => settings(app, buf, page, chosen),
        (Tab::Accounts, _) => {
            // A high bar takes one line more than the two that the page leaves free.
            let more = bar::end(area).saturating_sub(3);
            tiles::accounts(app, buf, level(area, more, area.height));
        }
        (Tab::Workers, _) => workers(app, buf, body),
        _ => {
            // The talk begins with a line of air of its own.
            let body = level(above, bar::end(area).min(3), above.height);
            let main = column(body, 0, area.width - side);
            let beside = column(above, area.width - side, side);
            let has_status = match (has_side, is_talk) {
                (false, _) => false,
                (_, true) => goal_beside(app, buf, beside),
                _ => sidebar(app, buf, beside),
            };
            let beside = Beside {
                has_side,
                has_status,
            };
            talk(app, buf, inset(main, 3), beside, names_tab);
        }
    }
}

/// What stands beside the talk, and so not under it.
#[derive(Clone, Copy)]
struct Beside {
    has_side: bool,
    /// The status had room there.
    has_status: bool,
}

/// The talk, how the goal stands, and the field.
fn talk(app: &mut App, buf: &mut Buffer, area: Rect, beside: Beside, names_tab: bool) {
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
    let mut keys = match app.names.fit.is_empty() {
        true => keys_of_talk(app, beside.has_side),
        false => KEYS_OF_NAMES.to_vec(),
    };
    keys.retain(|(key, _)| *key != "tab" || !names_tab);
    let room = footer(app, buf, area, &keys);
    press_word(app, area, &keys, START_WORD, At::Start);
    let high = field_height(app, room);
    let at = level(room, room.height - high, high);
    field(app, buf, at);
    let above = level(room, 0, room.height - high);
    let mut room = above;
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
    let (lines, places) = standing_lines(app, usize::from(room.width), most, beside);
    let gap = air(room);
    let high = lines.len() as u16;
    let at = level(room, room.height.saturating_sub(high + gap), high);
    draw_lines(buf, at, &lines);
    let places = places
        .into_iter()
        .map(|(y, what)| (row(at, y as u16), what));
    app.places.extend(places);
    let talk = level(room, 0, room.height.saturating_sub(high + 2 * gap));
    match app.view.goal {
        Some(_) => said(app, buf, talk),
        None => intro(app, buf, talk),
    }
    names(app, buf, above);
    command(app, buf, above);
}

/// Where this word is the first of the keys, it can be pressed.
fn press_word(app: &mut App, area: Rect, keys: &[(&str, &str)], word: &str, what: At) {
    let has_keys = app.busy.is_none() && app.note.is_none() && app.fault.is_none();
    let first = keys.first().filter(|(key, _)| *key == word && has_keys);
    if let Some((_, does)) = first {
        let wide = (width(word) + 1 + width(does)) as u16;
        let at = column(level(area, area.height - 1, 1), 0, wide);
        app.places.push((at, what));
    }
}

/// What stands in the talk before the first words.
fn intro(app: &App, buf: &mut Buffer, room: Rect) {
    let mut text = Text::new(room);
    text.say("Tell me what you want to do.", bold(theme::INK));
    text.say(
        "We work it out together, and /start begins the work.",
        ink(theme::MUTE),
    );
    text.say("", Style::default());
    text.say(&app.start, ink(theme::FAINT));
    let keeper = format!("You talk to the keeper: {}.", keeper_words(&app.view));
    text.say(&keeper, ink(theme::FAINT));
    text.draw(buf, level(room, 1, room.height), 0);
}

/// What the command does, in the lines above the field, while it is typed.
fn command(app: &mut App, buf: &mut Buffer, room: Rect) {
    // While files are offered that place is theirs.
    let typed = app.command().filter(|_| app.names.fit.is_empty());
    // Nor does it do anything while the owner puts something in other words.
    let Some(typed) = typed.filter(|_| app.rewording.is_none()) else {
        return;
    };
    let v = &app.view;
    let has_words = matches!(&typed, Command::Whole(words) if !words.is_empty());
    let (word, _) = app.commands();
    // Without a goal of its own a talk leaves the one that was in force.
    let is_same = v.draft.is_none() || v.draft == v.goal;
    let does = match (&v.goal, &v.draft) {
        (None, _) => "and your words behind it: the work begins at once, without a talk",
        _ if v.has_begun() && has_words => {
            "stops the workers and says this to the keeper, to change the goal"
        }
        _ if v.has_begun() => "stops the workers, and we change the goal together",
        _ if v.is_again() && has_words => "says this to the keeper, and the work goes on",
        _ if v.is_again() && is_same => "goes on with the goal as it was",
        _ if v.is_again() => "goes on with the goal as it stands now",
        (_, None) => "begins the work with your first words as the goal",
        _ if has_words => "says this to the keeper and begins the work",
        _ => "begins the work with the goal as it stands",
    };
    // What is not in the start is not there for the work. Before the first words it stands above.
    let more = match v.has_begun() {
        true => "Measurements and instruments stay. For a small change just tell me.",
        false if v.goal.is_some() && !v.is_again() => &app.start,
        false => "",
    };
    let text = inset(room, 2);
    let mut lines = flow(
        &[
            (format!("{word}  "), bold(theme::INK)),
            (does.to_string(), ink(theme::MUTE)),
        ],
        text.width.into(),
    );
    if !more.is_empty() {
        let more = wrap(more, text.width.into()).into_iter();
        lines.extend(more.map(|l| Line::styled(l, ink(theme::FAINT))));
    }
    lines.truncate(room.height.into());
    let at = over(app, buf, room, lines.len() as u16);
    draw_lines(buf, inset(at, 2), &lines);
}

/// Clears so many lines right above the field, and a line of air over them. They cover what stands
/// there, so that nothing moves with each letter.
fn over(app: &mut App, buf: &mut Buffer, room: Rect, high: u16) -> Rect {
    let whole = (high + 1).min(room.height);
    let at = level(room, room.height - whole, whole);
    clear(buf, at, theme::BG);
    // What they cover cannot be pressed. The talk is larger, and stays below them.
    let is_covered = |place: Rect, what: &At| *what != At::Text && place.intersects(at);
    app.places.retain(|(place, what)| !is_covered(*place, what));
    level(at, whole - high, high)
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

pub(super) fn draw_lines(buf: &mut Buffer, area: Rect, lines: &[Line<'static>]) {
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

/// What the keeper said about where the goal stands, in at most `most` lines with its age at the end.
/// Nothing when it said nothing, and in a talk about the goal: it was about the work before.
fn status_above(app: &App, wide: usize, most: usize) -> Vec<Line<'static>> {
    let status = app.view.status.as_ref().filter(|_| !app.view.is_draft);
    let Some(status) = status else {
        return Vec::new();
    };
    let age = ago(status.at, app.now);
    let mut rows = at_most(&status.text, wide, most);
    let left = wide.saturating_sub(width(&age) + 2);
    if rows.last().is_some_and(|last| width(last) > left) {
        if rows.len() < most {
            rows.push(String::new());
        } else if let Some(last) = rows.last_mut() {
            *last = cut(last, left);
        }
    }
    let mut lines: Vec<Line> = rows
        .into_iter()
        .map(|r| Line::styled(r, ink(theme::INK)))
        .collect();
    if let Some(last) = lines.last_mut() {
        let gap = if last.width() == 0 { "" } else { "  " };
        last.push_span(Span::styled(format!("{gap}{age}"), ink(theme::FAINT)));
    }
    lines
}

/// The same for the sidebar, with the age and a line of air under it.
fn status_beside(app: &App, wide: usize, most: usize) -> Vec<Line<'static>> {
    let Some(status) = &app.view.status else {
        return Vec::new();
    };
    let rows = at_most(&status.text, wide, most).into_iter();
    let mut lines: Vec<Line> = rows.map(|r| Line::styled(r, ink(theme::INK))).collect();
    lines.push(Line::styled(ago(status.at, app.now), ink(theme::FAINT)));
    lines.push(Line::default());
    lines
}

/// How the goal stands, in at most `most` lines: the sentence is the last to go. Without a sidebar
/// the tasks, what is watched and the last result stand here, and the status above all of it, also
/// when the sidebar had no room for it. Also which lines can be pressed.
fn standing_lines(
    app: &App,
    wide: usize,
    most: usize,
    beside: Beside,
) -> (Vec<Line<'static>>, Vec<(usize, At)>) {
    let v = &app.view;
    let standing = standing(v, app.now);
    // Before the first words nothing stands, and only what keeps the owner from them is said.
    if v.goal.is_none() && standing.mood != Mood::Blocked {
        return (Vec::new(), Vec::new());
    }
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
    let named = standing.names.into_iter();
    let named = named.flat_map(|of| (0..lines.len()).map(move |y| (y, At::Result(of.clone()))));
    let mut places: Vec<(usize, At)> = named.collect();
    let above = |tasks: usize, left: usize| {
        let mut forms = [2, 1].map(|n| status_above(app, wide, n)).into_iter();
        let form = forms.find(|rows| tasks + rows.len() <= left);
        // Of many tasks the list says how many more there are. The status has no other place.
        let form = form.or_else(|| (left > 1).then(|| status_above(app, wide, 1)));
        form.filter(|_| !beside.has_status).unwrap_or_default()
    };
    let mut status;
    if beside.has_side {
        status = above(0, most.saturating_sub(lines.len()));
    } else if v.is_draft || v.goal.is_none() {
        status = Vec::new();
        if let Some(line) = goal_in_short(app, wide).filter(|_| lines.len() < most) {
            places.push((lines.len(), At::Goal));
            lines.push(line);
        }
    } else {
        let faint = ink(theme::FAINT);
        let mut under: Vec<Line> = Vec::new();
        let result = last_result(v).map(|(of, result)| {
            under.push(Line::styled(cut(&result, wide), faint));
            of
        });
        let first = under.len();
        for a in &v.accounts {
            let Some(mut one) = tiles::in_short(app, a, wide) else {
                continue;
            };
            match under[first..].last_mut() {
                Some(row) if row.width() + 3 + one.width() <= wide => {
                    row.push_span(Span::raw("   "));
                    row.spans.append(&mut one.spans);
                }
                _ => under.push(one),
            }
        }
        let left = most.saturating_sub(lines.len() + under.len());
        // It is the first to go, but not while one is down.
        let watching = watching(v, wide, theme::FAINT);
        let is_down = watching.as_ref().is_some_and(|(_, is_down)| *is_down);
        let left = left.saturating_sub(is_down.into());
        // The status is the second, but for one line.
        let tasks = open_tasks(v).len();
        status = above(tasks, left);
        let left = left - status.len();
        let watching = watching.filter(|_| is_down || tasks < left);
        let left = left - usize::from(watching.is_some() && !is_down);
        lines.extend(task_lines(app, wide, left));
        if let Some((watching, _)) = watching {
            places.push((lines.len(), At::Watching));
            lines.push(watching);
        }
        places.extend(result.map(|of| (lines.len(), At::Result(of))));
        lines.extend(under);
    }
    // They all stand under the status.
    let first = status.len();
    status.append(&mut lines);
    status.truncate(most);
    let places = places.into_iter().map(|(y, at)| (y + first, at));
    (status, places.filter(|(y, _)| *y < most).collect())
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
    let v = &app.view;
    if v.is_draft {
        // One keeper stays for the whole talk: what counts is how long this answer takes.
        let since = last_of_owner(v).unwrap_or(session.started_at);
        return lasted(app.now - since.max(session.started_at));
    }
    let words = lasted(app.now - session.started_at);
    let tokens = app.streams.of(session).map_or(0, |a| a.tokens.new);
    match tokens {
        0 => words,
        n => format!("{words}, {} tokens", many(n)),
    }
}

/// Words of several styles as lines, broken at spaces.
pub(super) fn flow(words: &[(String, Style)], wide: usize) -> Vec<Line<'static>> {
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
            .map(|s| app.view.name_of(&s.account))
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

/// Beside the talk: the dashboard, where the goal stands, who is at work and on what, what is
/// watched, how much of the accounts is left, the last result. Returns whether the status is there.
fn sidebar(app: &mut App, buf: &mut Buffer, whole: Rect) -> bool {
    let area = column(whole, 3, whole.width - 5);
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
                Span::styled(v.name_of(&s.account), bold(tone_of_id(&s.account))),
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

    let result = last_result(v).map(|(of, words)| {
        let mut rows = wrap(&words, wide);
        rows.truncate(4);
        (of, rows)
    });
    let tasks = open_tasks(v);
    let with_tasks: usize = tasks
        .iter()
        .map(|t| 1 + worker_of(v, t).iter().count())
        .sum();
    let with_tasks = with_tasks.max(1);
    let least = with_tasks.min(SOME_TASKS);
    let watching = watching(v, wide, theme::MUTE);
    let is_down = watching.as_ref().is_some_and(|(_, is_down)| *is_down);
    let mut others = lines.len() + 2 + result.as_ref().map_or(0, |(_, r)| r.len() + 1);
    others += if is_down { 2 } else { 0 };
    let room = usize::from(area.height);

    // The dashboard is the first that gives way: it gets smaller until all of the rest is in sight.
    let page = Page::of(app);
    let most = room.saturating_sub(1 + others + least);
    let accounts = tiles::beside(app, wide, most, false).len();
    // What is watched is the second, but not while one is down, and the status is the third: it is
    // cut before it goes.
    let above = if page.is_some() { 2 } else { 1 };
    let has_room = |more: usize| above + others + with_tasks + accounts + more <= room;
    let mut forms = [3, 2, 1].map(|n| status_beside(app, wide, n)).into_iter();
    let status = forms.find(|rows| has_room(rows.len()));
    let has_both = status.as_ref().is_some_and(|rows| has_room(rows.len() + 2));
    let status = status.unwrap_or_default();
    let watching = watching.filter(|_| is_down || has_both);
    others += status.len();
    others += if watching.is_some() && !is_down { 2 } else { 0 };
    // Under the lowest square the keeper has one line, and what that saves is the air above it.
    let is_short = lines[0].0.width() + 2 + lines[1].0.width() <= wide;
    let saves = |high: u16| u16::from(is_short && high == bar::SQUARE[1]);
    let fits = |lines: u16, tasks| usize::from(lines) + others + tasks + accounts <= room;
    let fits_whole = |high: &u16| fits(high + 1 - saves(*high), with_tasks);
    let (high, after) = match bar::SQUARE.into_iter().find(fits_whole) {
        _ if page.is_none() => (0, 1),
        Some(high) => (high, 1),
        None => (1, fits(2, least).into()),
    };
    let saved = saves(high);
    if saved > 0 {
        let who = lines.remove(1).0;
        lines[0].0.spans.push("  ".into());
        lines[0].0.spans.extend(who);
    }
    let has_status = !status.is_empty();
    lines.splice(0..0, status.into_iter().map(|line| (line, None)));
    let area = level(area, high + after, area.height);
    for y in whole.y + if high > 1 { high } else { 0 }..whole.bottom() {
        buf[(whole.x, y)].set_symbol("│").set_fg(theme::HAIR);
    }

    // The accounts keep their room, and the workers take what is left.
    let free = usize::from(area.height).saturating_sub(others - usize::from(saved));
    let kept = match with_tasks + accounts <= free {
        true => with_tasks,
        false => least,
    };
    let used = tiles::beside(app, wide, free - kept.min(free), true);
    let room = free.saturating_sub(used.len());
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
            let name = v.name_of(&session.account);
            let does = does.map_or(name.clone(), |does| format!("{name} · {does}"));
            let does = format!("  {}", cut(&does, wide - 2));
            lines.push((Line::styled(does, ink(theme::FAINT)), Some(its)));
        }
    }
    lines.push((Line::default(), None));
    if let Some((watching, _)) = watching {
        lines.push((watching, Some(At::Watching)));
        lines.push((Line::default(), None));
    }

    lines.extend(used.into_iter().map(|line| (line, Some(tiles::OPENS))));
    if let Some((of, rows)) = result {
        lines.push((Line::default(), None));
        let its = |r| {
            (
                Line::styled(r, ink(theme::MUTE)),
                Some(At::Result(of.clone())),
            )
        };
        lines.extend(rows.into_iter().map(its));
    }

    let drawn: Vec<Line> = lines.iter().map(|(l, _)| l.clone()).collect();
    draw_lines(buf, area, &drawn);
    let places = lines.into_iter().enumerate();
    let places = places.filter_map(|(y, (_, at))| Some((row(area, y as u16), at?)));
    app.places.extend(places);
    if let Some(page) = page {
        let at = level(column(whole, 0, whole.width - 2), 0, high);
        bar::square(app, buf, at, page);
    }
    has_status
}

/// Beside the talk about a draft: the goal as it takes shape, and above it the dashboard where the work
/// before has left one. What is new since the owner last wrote has a mark at its left. No status stands
/// there.
fn goal_beside(app: &mut App, buf: &mut Buffer, whole: Rect) -> bool {
    let mut whole = whole;
    if let Some(page) = Page::of(app) {
        let high = if whole.height < 24 { 1 } else { bar::SQUARE[0] };
        let at = level(column(whole, 0, whole.width - 2), 0, high);
        bar::square(app, buf, at, page);
        whole = level(whole, high, whole.height);
    }
    for y in whole.y..whole.bottom() {
        buf[(whole.x, y)].set_symbol("│").set_fg(theme::HAIR);
    }
    let area = level(column(whole, 4, whole.width - 7), 1, whole.height);
    line(buf, area, 0, "Goal", ink(theme::FAINT));
    let area = level(area, 2, area.height);
    if app.goal_text().is_none() {
        paragraph(buf, area, 0, 0, NO_GOAL_YET, ink(theme::FAINT));
        return false;
    }
    let lines = app.goal_lines(area.width.into());
    let mut at = app.goal_scroll.fit(lines.len(), area.height);
    if std::mem::take(&mut app.has_goal_moved) {
        // What is new comes into sight.
        let first = lines.iter().position(|(_, is_new)| *is_new);
        let in_sight = at..at + usize::from(area.height);
        if let Some(first) = first.filter(|first| !in_sight.contains(first)) {
            app.goal_scroll.at = first.saturating_sub(1);
            at = app.goal_scroll.fit(lines.len(), area.height);
        }
    }
    draw_goal(buf, area, &lines[at..]);
    let with_gap = Rect {
        width: area.width + 1,
        ..area
    };
    scrollbar(buf, with_gap, at, lines.len());
    app.places.push((whole, At::Goal));
    false
}

fn draw_goal(buf: &mut Buffer, area: Rect, lines: &[(Line<'static>, bool)]) {
    for (y, (words, is_new)) in (0..area.height).zip(lines) {
        draw_lines(buf, row(area, y), std::slice::from_ref(words));
        if *is_new {
            let mark = &mut buf[(area.x - 2, area.y + y)];
            mark.set_symbol("▎").set_fg(theme::LINK);
        }
    }
}

/// The goal as a page that only reads.
fn whole_goal(app: &mut App, buf: &mut Buffer, page: Rect) {
    let mut keys = vec![("esc", "back")];
    if app.offers_goal_word() {
        keys.insert(0, (GOAL_WORD, "change it"));
    }
    let room = footer(app, buf, page, &keys);
    press_word(app, page, &keys, GOAL_WORD, At::GoalWord);
    line(buf, room, 0, "Goal", ink(theme::FAINT));
    let room = level(room, 1 + air(room), room.height);
    if app.goal_text().is_none() {
        line(buf, room, 0, NO_GOAL_YET, ink(theme::FAINT));
        return;
    }
    let lines = app.goal_lines(room.width.into());
    let at = app.scroll.fit(lines.len(), room.height);
    draw_goal(buf, room, &lines[at..]);
    let with_gap = Rect {
        width: room.width + 1,
        ..room
    };
    scrollbar(buf, with_gap, at, lines.len());
}

/// `Goal  Export of the orders  ctrl+g opens it`: where it has no place beside the talk.
fn goal_in_short(app: &App, wide: usize) -> Option<Line<'static>> {
    let text = app.goal_text()?;
    let is_new = app.draft_before.as_ref().is_some_and(|was| was != text);
    let head = if is_new { "Goal, changed  " } else { "Goal  " };
    let opens = ["  ctrl+g", " opens it"];
    let left = wide.saturating_sub(width(head) + width(&opens.concat()));
    Some(Line::from(vec![
        Span::styled(head, ink(theme::FAINT)),
        Span::styled(title_of(text, left), ink(theme::MUTE)),
        Span::styled(opens[0], bold(theme::MUTE)),
        Span::styled(opens[1], ink(theme::FAINT)),
    ]))
}

/// The first line of a goal that has words, without the marks of Markdown.
fn title_of(text: &str, wide: usize) -> String {
    // Wide enough that a line is cut and not broken.
    let lines = text.lines().flat_map(|l| prose(l, 1000));
    let mut lines = lines.map(|l| l.to_string());
    let first = lines.find(|l| l.contains(char::is_alphanumeric));
    cut(first.unwrap_or_default().trim(), wide)
}

/// The fewest lines that the workers keep before the accounts take less room.
const SOME_TASKS: usize = 8;

fn keys_of_talk(app: &App, has_side: bool) -> Vec<(&'static str, &'static str)> {
    let is_typing = !app.composer.text().trim().is_empty();
    let is_thinking = keeper_at_work(&app.view).is_some();
    let is_out = app.has_no_keeper();
    let mut keys = Vec::new();
    if app.rewording.is_some() {
        let does = if is_out {
            "pick a keeper"
        } else {
            "go on from here"
        };
        keys.extend([("enter", does), ("esc", "cancel")]);
        keys.push((app.new_line, "new line"));
        return keys;
    }
    let is_draft = app.view.is_draft;
    let begins = match app.view.is_again() {
        true => "go on with the work",
        false => "begin the work",
    };
    let has_goal = app.goal_text().is_some();
    match app.command() {
        _ if is_out => {}
        Some(Command::Part) => return vec![("enter", "write it out")],
        Some(Command::Whole(_)) => {
            let does = match app.view.has_begun() {
                true => "change the goal",
                false => begins,
            };
            return vec![("enter", does), (app.new_line, "new line")];
        }
        None if is_draft && !is_typing && (has_goal || !is_thinking) => {
            keys.push((START_WORD, begins));
        }
        None => {}
    }
    if is_typing {
        keys.push(("enter", if is_out { "pick a keeper" } else { "send" }));
    }
    if is_thinking {
        keys.push(("esc", "stop"));
    }
    if is_typing {
        keys.push((app.new_line, "new line"));
    }
    // Without a sidebar the line that names the goal says it.
    if is_draft && !is_typing && has_goal && has_side {
        keys.push(("ctrl+g", "goal"));
    }
    let has_talk = app.view.goal.is_some();
    if !is_thinking && !app.prompts().is_empty() {
        keys.push(("esc esc", "rewind"));
    }
    keys.push(("tab", "next page"));
    if is_draft || !has_talk {
        return keys;
    }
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
    } else if app.left_by(&ids[app.task.index()]).is_some() {
        keys.insert(1, ("enter", "result"));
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
            let high = who_is_on(app, buf, right_of, task);
            level(right_of, high, right_of.height)
        }
        None => right_of,
    };
    let lines = app.task_lines(&ids[chosen], usize::from(right_of.width));
    tail(app, buf, right_of, &lines);
    app.places.push((right_of, At::Text));
}

/// `Claude 1  opus high  3m 05s, 24.5k tokens` above what a worker does, and under it when another
/// model answered. Returns how many lines that takes.
fn who_is_on(app: &App, buf: &mut Buffer, area: Rect, task: &Task) -> u16 {
    let mut its = app.view.sessions.iter().rev();
    let Some(session) = its.find(|s| s.task.as_ref() == Some(&task.id)) else {
        let why = task.why.as_deref().unwrap_or_default();
        let words = match task.state {
            TaskState::Stopped => {
                let mut why = first_line(why).chars();
                let first = why.next().into_iter().flat_map(char::to_uppercase);
                let why: String = first.chain(why.clone()).collect();
                format!("Stopped before it began. {why}")
            }
            _ => "It waits for an account.".to_string(),
        };
        let mut words = wrap(&words, area.width.into());
        words.truncate(area.height.into());
        for (i, words) in words.iter().enumerate() {
            line(buf, area, i as u16, words, ink(theme::FAINT));
        }
        return words.len() as u16;
    };
    let name = app.view.name_of(&session.account);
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
    let Some(other) = chat::other_model(&app.streams, session) else {
        return 1;
    };
    let other = cut(&other, usize::from(area.width));
    line(buf, area, 1, &other, ink(theme::MUTE));
    2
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
    let mut trouble = Text::new(page);
    if let Some(why) = &app.view.page_trouble {
        trouble.say(why, ink(theme::STOP));
    }
    // It stands nowhere else, so the rows scroll before it goes. They keep half of the room.
    let gap = air(room).max(1);
    let under = match trouble.height() {
        0 => 0,
        high => (high + gap).min(list.height / 2),
    };
    let high = (items.len() as u16).min(list.height - under);
    trouble.draw(buf, level(list, high + gap, list.height), 0);
    let list = level(list, 0, high);
    let at = place_of(chosen, &items);
    let skip = (at + 1).saturating_sub(usize::from(high));
    for (y, item) in (0..high).zip(&items[skip..]) {
        let place = beside(row(list, y));
        let is_chosen = usize::from(y) + skip == at;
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
            Item::NoPage => "a web page that the keeper builds for you".to_string(),
            Item::Result => given(&app.view)
                .map(|(of, place)| format!("{}, {place}", of.version))
                .unwrap_or_default(),
            Item::Instruments => "what the keeper built, and what changed".to_string(),
            Item::Goal => title_of(app.goal_text().unwrap_or_default(), inside.width.into()),
            Item::Notifications => if app.view.is_quiet { "off" } else { "on" }.to_string(),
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
}

/// `Claude, opus, high`
fn keeper_words(v: &View) -> String {
    match v.keeper.as_deref().and_then(Want::read) {
        None => "any account, with its usual model".to_string(),
        Some(want) => {
            let parts = [Some(who_words(v, &want)), want.model, want.effort];
            parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
        }
    }
}

/// Of accounts with the same name the number says which one it is.
fn who_words(v: &View, want: &Want) -> String {
    let id = want.account.as_deref().unwrap_or(want.vendor.as_str());
    let name = v.name_of(id);
    let mut others = v.accounts.iter().chain(&v.others).filter(|a| a.id != id);
    match place(id) {
        Some((_, number)) if others.any(|a| name_of(a) == name) => format!("{name} ({number})"),
        _ => name,
    }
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
    let words =
        "While it cannot be used, no other one answers for it. A keeper that is at work now \
        stays until it ends.";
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
        (KeeperRow::Account, Some(want)) => ("Account  ", who_words(&app.view, want), true),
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
            let its =
                usual_effort(want.vendor).filter(|e| app.efforts(want).iter().any(|o| o == e));
            let effort = match (&want.effort, its) {
                (Some(effort), _) => effort.clone(),
                (None, Some(its)) => format!("{USUAL}, {its}"),
                _ if is_in_the_name && want.model.is_some() => "As the model says".to_string(),
                _ => usual(),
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
    let is_on = app.view.running && !app.view.stopped && !app.view.is_owners_turn;
    let last = last.filter(|_| is_on)?;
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
    let does = match app.view.is_draft {
        true => {
            "It comes back into the field. When you send it, the keeper forgets what came \
                after it, and the goal is as it was then."
        }
        false => {
            "It comes back into the field. When you send it, the keeper forgets what came \
                after it. Workers go on, and their work stays."
        }
    };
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
    if app.view.instruments.len() == 1 {
        keys.remove(0);
    }
    let room = footer(app, buf, page, &keys);
    let title = app.instruments_word();
    line(buf, room, 0, title, bold(theme::INK));
    let mut now = Text::new(page);
    if let Some(words) = no_instrument(&app.view) {
        now.say(&words, ink(theme::FAINT));
    }
    for trouble in watched(&app.view).iter().filter_map(|s| s.trouble.as_ref()) {
        now.say(trouble, ink(theme::STOP));
    }
    // The sets keep half of the room, however many services are down.
    let high = now.height().min(room.height / 2);
    now.draw(buf, level(room, 1, high), 0);
    let list = level(room, 1 + high + air(room), room.height);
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
    let rows = wrap(words, usize::from(page.width)).into_iter();
    let lines: Vec<Line> = rows.map(|r| Line::styled(r, ink(theme::INK))).collect();
    scrolled(app, buf, room, &lines);
}

/// What a version changed: the files first, and then their lines.
fn changes(app: &mut App, buf: &mut Buffer, page: Rect) {
    let room = footer(app, buf, page, &[("esc", "back")]);
    let Front::Changes(of, read, _) = &app.front else {
        return;
    };
    let wide = usize::from(page.width);
    let faint = ink(theme::FAINT);
    let since = match of.since.as_str() {
        START => "the start",
        since => since,
    };
    let mut head = vec![(format!("{}, since {since}", of.version), bold(theme::INK))];
    let mut lines = Vec::new();
    match read.as_deref() {
        None => lines.push(Line::styled("One moment", faint)),
        Some(Err(why)) => lines.extend(flow(&[(why.clone(), ink(theme::STOP))], wide)),
        Some(Ok(all)) if all.count == 0 => lines.push(Line::styled("Nothing changed.", faint)),
        Some(Ok(all)) => {
            let (files, come, gone) = (count(all.count, "file"), all.come, all.gone);
            head.push((format!("  {files}, +{come} −{gone}"), faint));
            lines = changed_files(all, wide);
        }
    }
    let mut all = flow(&head, wide);
    all.push(Line::default());
    all.append(&mut lines);
    scrolled(app, buf, room, &all);
}

fn changed_files(all: &Changes, wide: usize) -> Vec<Line<'static>> {
    let faint = ink(theme::FAINT);
    let mut lines = Vec::new();
    for file in &all.files {
        let behind = match file.numbers {
            None => Span::styled("  not text", faint),
            // It only has another name, or other rights.
            Some((0, 0)) => Span::raw(""),
            Some((come, gone)) => chat::numbers(come, gone),
        };
        let name = match &file.was {
            Some(was) => format!("{was} → {}", file.name),
            None => file.name.clone(),
        };
        let name = fold(
            &name.replace('\n', " "),
            wide.saturating_sub(behind.width()),
        );
        lines.extend(name.into_iter().map(|r| Line::styled(r, ink(theme::INK))));
        lines.last_mut().expect("a name").push_span(behind);
    }
    let more = all.count - all.files.len();
    if more > 0 {
        lines.push(Line::styled(format!("and {more} more"), faint));
    }
    for file in all.files.iter().filter(|f| !f.lines.is_empty()) {
        lines.push(Line::default());
        let name = fold(&file.name.replace('\n', " "), wide);
        lines.extend(name.into_iter().map(|r| Line::styled(r, bold(theme::INK))));
        lines.extend(file.lines.iter().flat_map(|l| chat::changed(l, wide, true)));
    }
    let missing = all.missing();
    if missing > 0 {
        let words = format!("Not shown: {}.", count(missing, "more changed line"));
        lines.extend([Line::default(), Line::styled(words, faint)]);
    }
    lines
}

/// A few entries in front of the screen. Returns where each entry is.
fn panel(buf: &mut Buffer, area: Rect, items: &[&str], chosen: usize) -> Vec<Rect> {
    fx::dim(buf, area, 0.72);
    let w = 38.min(area.width - 2);
    let h = (items.len() as u16 + 4).min(area.height);
    let at = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) * 2 / 5,
        width: w,
        height: h,
    };
    clear(buf, at, theme::BG);
    let inside = kit::pane(buf, at, "", "");
    let mut places = Vec::new();
    for (y, words) in (1..).zip(items) {
        let at = row(inside, y);
        let style = if places.len() == chosen {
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
