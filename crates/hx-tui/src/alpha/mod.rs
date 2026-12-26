//! The window of `hx`: one goal in one project, one thing on the screen at a time.
//!
//! [`data`] reads, [`screens`] says which screen is shown and draws it. Here is what keys do, and
//! the loop. Whatever may take a while runs on a thread of its own, so the window always answers.

pub mod data;
pub mod screens;

use std::io;
use std::mem::take;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use hx_adapters::accounts::{connect, shown, use_present, VENDORS};
use hx_adapters::ProviderKind;
use hx_bench::common::{plain, BenchError};
use hx_bench::goal::start_goal;
use hx_bench::owner_decisions::OwnerDecision;
use hx_bench::services::address;
use hx_bench::supervisor::{send_owner_command, OwnerCommand};
use ratatui::Frame;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use self::data::View;
use self::screens::{account_name, screen_of, standing, Offers, Screen};
use crate::actions::TuiResult;
use crate::composer::Composer;
use crate::fx::Depth;
use crate::kit::{Cursor, Scroll};
use crate::{install_panic_hook, Ending, Guard};

/// How often the records are read.
const LOOK: Duration = Duration::from_secs(1);
/// How long a running supervisor may take to answer. It does so between two passes, and in one it
/// may ask several vendors about their limits.
const ANSWER: Duration = Duration::from_secs(60);
/// A supervisor that does not run is started again after this long, and not sooner.
const START_AGAIN: Duration = Duration::from_secs(30);
/// What Enter agrees to must have been in sight this long: an Enter meant for the screen before
/// must agree to nothing.
const IN_SIGHT: TimeDelta = TimeDelta::milliseconds(600);
/// How long good news stays. Bad news stays until the next key.
const GOOD_NEWS: TimeDelta = TimeDelta::seconds(4);

const NO_ANSWER: &str = "No answer yet. Try once more.";
const NOT_KNOWN: &str =
    "I do not know yet whether that arrived. Look above before you send it again.";

pub struct Window {
    pub root: PathBuf,
    pub project: PathBuf,
    /// Starts the supervisor of a home when none runs.
    #[allow(clippy::type_complexity)]
    pub ensure_running: Box<dyn Fn(&Path) -> io::Result<()>>,
}

/// What the owner has decided, for the loop to carry out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    Leave,
    /// `account` is an id, or `None` for a new one.
    SignIn {
        vendor: ProviderKind,
        account: Option<String>,
    },
    /// Takes the sign-in that the tool has on this Mac.
    UseHere(ProviderKind),
    Start(String),
    Say(String),
    Stop,
    GoOn,
    /// Reads the files of an instrument.
    Read(String),
    OpenPage(u16),
    /// Ends this goal.
    End,
}

/// What stands in front of the screen.
#[derive(Debug, Clone, PartialEq)]
enum Front {
    Nothing,
    /// The panel of Esc, and what is chosen in it: its rows come and go.
    Menu(Item),
    /// The history of the instruments, the newest first, and the chosen entry.
    History(usize),
    /// The files of the chosen one.
    Papers(String, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Back,
    Stop,
    GoOn,
    Instruments,
    Page,
    Accounts,
    SomethingNew,
    LeaveAtWork,
    Leave,
}

impl Item {
    fn words(self, app: &App) -> &'static str {
        match self {
            Self::Back => "Go back",
            Self::Stop => "Stop",
            Self::GoOn => "Go on",
            Self::Instruments => app.instruments_word(),
            Self::Page => "Page",
            Self::Accounts => "Accounts",
            Self::SomethingNew => "End this, start something new",
            Self::LeaveAtWork => "Leave, work goes on",
            Self::Leave => "Leave",
        }
    }
}

/// A row of the accounts: one that is there, or one to add.
struct AccountRow {
    id: String,
    name: String,
    /// What Enter does. Nothing is left to do on an account that is connected.
    does: Option<Do>,
}

/// Everything on the screen. Keys change it; what must happen outside is returned as [`Do`].
pub struct App {
    view: View,
    has_view: bool,
    /// The clock of the window: every time on the screen is told against it.
    pub now: DateTime<Utc>,
    pub depth: Depth,
    /// What is typed. It is kept until it is sent, on every screen.
    pub composer: Composer,
    /// The width of the box on the last frame: Up and Down go by the lines that are seen.
    box_width: usize,
    /// What is on its way. It comes back when it does not arrive.
    sent: String,
    front: Front,
    /// The accounts stay in front until the owner goes on: there may be more than one to add.
    at_accounts: bool,
    chosen: Cursor,
    scroll: Scroll,
    /// Where the work would start.
    start: String,
    busy: Option<&'static str>,
    note: Option<String>,
    note_ends: Option<DateTime<Utc>>,
    /// Why there is nothing to show.
    fault: Option<String>,
    /// What Enter on the empty field did on the last frame, and since when it does that.
    in_sight: (Option<Do>, DateTime<Utc>),
}

impl App {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            view: View::default(),
            has_view: false,
            now,
            depth: Depth::default(),
            composer: Composer::default(),
            box_width: 0,
            sent: String::new(),
            front: Front::Nothing,
            at_accounts: false,
            chosen: Cursor::default(),
            scroll: Scroll::default(),
            start: String::new(),
            busy: None,
            note: None,
            note_ends: None,
            fault: None,
            in_sight: (None, now),
        }
    }

    /// Takes in what was read.
    pub fn show(&mut self, view: View) {
        let in_front = |app: &Self| {
            let said = app.view.messages.len() + app.view.instruments.len();
            (app.screen(), said)
        };
        let before = in_front(self);
        self.view = view;
        self.has_view = true;
        self.fault = None;
        self.at_accounts |= screen_of(&self.view) == Screen::Accounts;
        if self.front == Front::Nothing && in_front(self) != before {
            self.scroll = Scroll::default();
        }
    }

    pub fn show_start(&mut self, line: String) {
        self.start = line;
    }

    /// The files of the instrument that was chosen in the history.
    pub fn show_papers(&mut self, words: String) {
        if let Front::History(chosen) = self.front {
            self.front = Front::Papers(words, chosen);
            self.scroll = Scroll::default();
        }
    }

    pub fn say(&mut self, words: String, is_good: bool) {
        self.note = Some(words);
        self.note_ends = is_good.then(|| self.now + GOOD_NEWS);
    }

    /// A decision is on its way.
    pub fn begin(&mut self, act: &Do) {
        self.busy = Some(match act {
            Do::Start(_) => "Copying the project",
            Do::Stop => "Stopping",
            _ => "One moment",
        });
    }

    /// It is carried out, or it failed. What was typed for it then stands before what was typed
    /// since.
    pub fn end(&mut self, failed: Option<String>) {
        self.busy = None;
        let sent = take(&mut self.sent);
        let Some(why) = failed else { return };
        if !sent.is_empty() {
            let all = format!("{sent}\n{}", self.composer.text());
            self.composer = Composer::with(all.trim_end());
        }
        self.say(why, false);
    }

    /// `None` before the first view.
    fn screen(&self) -> Option<Screen> {
        if !self.has_view {
            return None;
        }
        Some(match self.at_accounts {
            true => Screen::Accounts,
            false => screen_of(&self.view),
        })
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        if self.note_ends.is_some_and(|t| t <= self.now) {
            (self.note, self.note_ends) = (None, None);
        }
        let does = self.offered().filter(|_| self.front == Front::Nothing);
        if does != self.in_sight.0 {
            self.in_sight = (does, self.now);
        }
        screens::draw(self, frame.buffer_mut());
    }

    /// What Enter on the empty field does on the screen in front.
    fn offered(&self) -> Option<Do> {
        match self.screen()? {
            Screen::Talk | Screen::Work => match standing(&self.view, self.now).offers? {
                Offers::GoOn => Some(Do::GoOn),
                Offers::SignIn(id) => Some(Do::SignIn {
                    vendor: self.view.accounts.iter().find(|a| a.id == id)?.vendor,
                    account: Some(id),
                }),
            },
            Screen::Accounts | Screen::Goal => None,
        }
    }

    fn menu_items(&self) -> Vec<Item> {
        let mut items = vec![Item::Back];
        let has_goal = self.view.goal.is_some();
        if has_goal {
            let stopped = self.view.stopped;
            items.push(if stopped { Item::GoOn } else { Item::Stop });
            if !self.view.instruments.is_empty() {
                items.push(Item::Instruments);
            }
            if self.view.port.is_some() {
                items.push(Item::Page);
            }
        }
        items.push(Item::Accounts);
        if has_goal {
            items.push(Item::SomethingNew);
        }
        let is_at_work = has_goal && !self.view.stopped;
        items.push(if is_at_work {
            Item::LeaveAtWork
        } else {
            Item::Leave
        });
        items
    }

    fn instruments_word(&self) -> &'static str {
        let mut history = self.view.instruments.windows(2);
        match history.any(|two| two[0].name != two[1].name) {
            true => "Instruments",
            false => "Instrument",
        }
    }

    fn account_rows(&self) -> Vec<AccountRow> {
        let here = self.view.here.iter().map(|vendor| AccountRow {
            id: format!("here {vendor}"),
            name: format!("{}, as you use it now", shown(*vendor)),
            does: Some(Do::UseHere(*vendor)),
        });
        let there = self.view.accounts.iter().map(|a| AccountRow {
            id: a.id.clone(),
            name: match a.already_here {
                true => format!("{}, as you use it now", account_name(&a.id)),
                false => account_name(&a.id),
            },
            does: (!a.signed_in).then(|| Do::SignIn {
                vendor: a.vendor,
                account: Some(a.id.clone()),
            }),
        });
        let to_add = VENDORS.map(|vendor| AccountRow {
            id: format!("add {vendor}"),
            name: format!("Add {}", shown(vendor)),
            does: Some(Do::SignIn {
                vendor,
                account: None,
            }),
        });
        there.chain(here).chain(to_add).collect()
    }

    pub fn paste(&mut self, text: &str) {
        if self.front != Front::Nothing || !self.has_field() {
            return;
        }
        let lost = self.composer.insert(text);
        if lost > 0 {
            let words = format!(
                "The last {lost} characters did not fit. Put a long text in a file and name it \
                 here."
            );
            self.say(words, false);
        }
    }

    fn has_field(&self) -> bool {
        !matches!(self.screen(), None | Some(Screen::Accounts))
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Do> {
        let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if is_ctrl && key.code == KeyCode::Char('c') {
            return Some(Do::Leave);
        }
        // One decision at a time, but the owner can go on writing.
        let is_enter = key.code == KeyCode::Enter && key.modifiers.is_empty();
        let decides = is_enter || key.code == KeyCode::Esc || self.front != Front::Nothing;
        if self.busy.is_some() && decides {
            return None;
        }
        (self.note, self.note_ends) = (None, None);
        match self.front.clone() {
            Front::Menu(chosen) => self.menu_key(key.code, chosen),
            Front::History(chosen) => self.history_key(key.code, chosen),
            Front::Papers(_, chosen) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.front = Front::History(chosen);
                    self.scroll = Scroll::default();
                } else {
                    self.scroll_key(key.code);
                }
                None
            }
            Front::Nothing => self.screen_key(key),
        }
    }

    fn menu_key(&mut self, code: KeyCode, chosen: Item) -> Option<Do> {
        let items = self.menu_items();
        let at = place_of(chosen, &items);
        match code {
            KeyCode::Up => self.front = Front::Menu(items[at.saturating_sub(1)]),
            KeyCode::Down => self.front = Front::Menu(items[(at + 1).min(items.len() - 1)]),
            KeyCode::Esc => self.front = Front::Nothing,
            KeyCode::Enter => {
                self.front = Front::Nothing;
                return self.choose(items[at]);
            }
            _ => {}
        }
        None
    }

    fn history_key(&mut self, code: KeyCode, chosen: usize) -> Option<Do> {
        let last = self.view.instruments.len().saturating_sub(1);
        match code {
            KeyCode::Up => self.front = Front::History(chosen.saturating_sub(1)),
            KeyCode::Down => self.front = Front::History((chosen + 1).min(last)),
            KeyCode::Esc => self.front = Front::Nothing,
            KeyCode::Enter => {
                let it = self.view.instruments.iter().rev().nth(chosen)?;
                return Some(Do::Read(it.id.clone()));
            }
            _ => {}
        }
        None
    }

    fn choose(&mut self, item: Item) -> Option<Do> {
        match item {
            Item::Back => None,
            Item::Stop => Some(Do::Stop),
            Item::GoOn => Some(Do::GoOn),
            Item::Instruments => {
                self.front = Front::History(0);
                None
            }
            Item::Page => self.view.port.map(Do::OpenPage),
            Item::Accounts => {
                self.at_accounts = true;
                None
            }
            Item::SomethingNew => Some(Do::End),
            Item::Leave | Item::LeaveAtWork => Some(Do::Leave),
        }
    }

    fn screen_key(&mut self, key: KeyEvent) -> Option<Do> {
        let is_ready = screen_of(&self.view) != Screen::Accounts;
        match (self.screen(), key.code) {
            (Some(Screen::Accounts), KeyCode::Esc) if is_ready => self.at_accounts = false,
            (_, KeyCode::Esc) => self.front = Front::Menu(Item::Back),
            (None, _) => {}
            (Some(Screen::Accounts), code) => return self.accounts_key(code),
            (Some(screen), KeyCode::Enter) if key.modifiers.is_empty() => {
                return self.enter(screen);
            }
            _ if self.composer.key(key) => {}
            (_, KeyCode::Up) if self.composer.step_line(self.box_width, false) => {}
            (_, KeyCode::Down) if self.composer.step_line(self.box_width, true) => {}
            (_, code) => self.scroll_key(code),
        }
        None
    }

    fn enter(&mut self, screen: Screen) -> Option<Do> {
        let typed = self.composer.text().trim().to_string();
        if !typed.is_empty() {
            self.composer = Composer::default();
            self.sent = typed.clone();
            return Some(match screen {
                Screen::Goal => Do::Start(typed),
                _ => Do::Say(typed),
            });
        }
        let does = self.offered()?;
        let (shown, since) = &self.in_sight;
        if shown.as_ref() != Some(&does) || self.now - *since < IN_SIGHT {
            return None;
        }
        Some(does)
    }

    fn accounts_key(&mut self, code: KeyCode) -> Option<Do> {
        let rows = self.account_rows();
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        self.chosen.follow(&ids);
        match code {
            KeyCode::Up => self.chosen.step(&ids, -1),
            KeyCode::Down => self.chosen.step(&ids, 1),
            KeyCode::Enter => {
                let does = rows[self.chosen.index()].does.clone();
                if does.is_none() {
                    self.at_accounts = false;
                }
                return does;
            }
            _ => self.scroll_key(code),
        }
        None
    }

    fn scroll_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.scroll.by(-1),
            KeyCode::Down => self.scroll.by(1),
            KeyCode::PageUp => self.scroll.by(-10),
            KeyCode::PageDown => self.scroll.by(10),
            _ => {}
        }
    }
}

/// An entry that is gone leaves `Go back`, the first one.
fn place_of(item: Item, items: &[Item]) -> usize {
    items.iter().position(|i| *i == item).unwrap_or(0)
}

/// The last line of an error, without its full stop, for a place inside a sentence.
fn last_line(error: &dyn std::fmt::Display) -> String {
    let words = error.to_string();
    let last = words.lines().rev().find(|l| !l.trim().is_empty());
    last.unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_string()
}

/// The same as a sentence of its own.
fn whole_line(error: &dyn std::fmt::Display) -> String {
    format!("{}.", last_line(error))
}

// ------------------------------------------------------------------------------------ the loop

/// What other threads tell the window.
enum News {
    View(io::Result<View>),
    Start(String),
    /// How a decision went, with the records as they are after it.
    Did(Result<Outcome, String>, io::Result<View>),
}

/// What to show after a decision was carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// The next screen says it.
    Seen,
    Sent,
    Papers(String),
}

/// The caller has made sure that there is a terminal.
pub fn run_window(w: Window) -> TuiResult<()> {
    let ending = Ending::default();
    ending.watch(&[SIGTERM, SIGHUP])?;
    // Ctrl+C in a sign-in ends that tool, not the window that waits for it.
    signal_hook::flag::register(SIGINT, Arc::new(AtomicBool::new(false)))?;
    install_panic_hook();
    crossterm::style::force_color_output(true);

    let mut app = App::new(Utc::now());
    app.depth = Depth::detect(|k| std::env::var(k).ok());
    let (tell, news) = channel();
    let look = keep_looking(&w, tell.clone());
    find_start(&w, &tell);
    let mut guard = Guard::enter()?;
    // The mouse stays with the terminal, so that a path on the screen can be copied.
    guard.toggle_mouse()?;
    let mut outside = Outside {
        w,
        tell,
        look,
        news,
        started: None,
    };
    while !ending.asked.load(Ordering::Relaxed) {
        outside.hear(&mut app);
        app.now = Utc::now();
        guard.screen.draw(|f| app.draw(f))?;
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let act = match event::read()? {
            Event::Key(key) if key.modifiers.contains(KeyModifiers::CONTROL) => match key.code {
                KeyCode::Char('z') => {
                    guard.suspend()?;
                    None
                }
                KeyCode::Char('l') => {
                    guard.screen.clear()?;
                    None
                }
                _ => app.key(key),
            },
            Event::Key(key) => app.key(key),
            Event::Paste(text) => {
                app.paste(&text);
                None
            }
            _ => None,
        };
        match act {
            None => {}
            Some(Do::Leave) => return Ok(()),
            Some(Do::SignIn { vendor, account }) => {
                match sign_in(&mut guard, &outside.w.root, vendor, account.as_deref())? {
                    Ok(words) => app.say(words, true),
                    Err(words) => app.say(words, false),
                }
                let _ = outside.look.send(());
            }
            Some(act) => outside.start(&mut app, act),
        }
    }
    Ok(())
}

/// The loop's side of the threads.
struct Outside {
    w: Window,
    tell: Sender<News>,
    /// Asks for a look before its time.
    look: Sender<()>,
    news: Receiver<News>,
    /// When the supervisor was last asked for.
    started: Option<Instant>,
}

impl Outside {
    fn hear(&mut self, app: &mut App) {
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::View(view) => self.take_in(app, view),
                News::Start(line) => app.show_start(line),
                News::Did(outcome, view) => {
                    app.end(outcome.as_ref().err().cloned());
                    match outcome {
                        Ok(Outcome::Seen) | Err(_) => {}
                        Ok(Outcome::Sent) => app.say("Sent.".to_string(), true),
                        Ok(Outcome::Papers(words)) => app.show_papers(words),
                    }
                    self.started = None;
                    self.take_in(app, view);
                }
            }
        }
    }

    fn take_in(&mut self, app: &mut App, view: io::Result<View>) {
        match view {
            Ok(view) => {
                self.keep_running(app, &view);
                // For the next goal: the project may have changed since this one began.
                if view.goal.is_none() && app.view.goal.is_some() {
                    find_start(&self.w, &self.tell);
                }
                app.show(view);
            }
            // The last picture stays; without one there is only this to say.
            Err(e) => app.fault = Some(format!("I could not read the records: {}.", last_line(&e))),
        }
    }

    fn keep_running(&mut self, app: &mut App, view: &View) {
        let Some(home) = &view.home else { return };
        let is_early = self.started.is_some_and(|t| t.elapsed() < START_AGAIN);
        if view.stopped || view.running || is_early {
            return;
        }
        self.started = Some(Instant::now());
        if let Err(e) = (self.w.ensure_running)(home) {
            app.say(whole_line(&e), false);
        }
    }

    /// Carries out a decision on a thread of its own.
    fn start(&mut self, app: &mut App, act: Do) {
        app.begin(&act);
        let (tell, view) = (self.tell.clone(), app.view.clone());
        let (root, project) = (self.w.root.clone(), self.w.project.clone());
        std::thread::spawn(move || {
            let outcome = carry_out(&root, &project, &view, act);
            let _ = tell.send(News::Did(outcome, data::read(&root, &project)));
        });
    }
}

/// Reads the records once a second, or when asked, for as long as the window is open.
fn keep_looking(w: &Window, tell: Sender<News>) -> Sender<()> {
    let (ask, asked) = channel();
    let (root, project) = (w.root.clone(), w.project.clone());
    std::thread::spawn(move || {
        while tell.send(News::View(data::read(&root, &project))).is_ok() {
            if asked.recv_timeout(LOOK) == Err(RecvTimeoutError::Disconnected) {
                break;
            }
        }
    });
    ask
}

fn find_start(w: &Window, tell: &Sender<News>) {
    let (project, tell) = (w.project.clone(), tell.clone());
    std::thread::spawn(move || {
        let _ = tell.send(News::Start(data::start_line(&project)));
    });
}

/// Lends the terminal to the vendor's own sign-in. The inner result is what to tell the owner.
fn sign_in(
    guard: &mut Guard,
    root: &Path,
    vendor: ProviderKind,
    account: Option<&str>,
) -> io::Result<Result<String, String>> {
    let mut connecting = match connect(root, vendor, account) {
        Ok(connecting) => connecting,
        Err(e) => return Ok(Err(whole_line(&e))),
    };
    let done = guard.lend(|| {
        println!(
            "The sign-in of {} opens now. hx does not see your password. If a window about \
             a keychain appears, press Cancel.\n",
            shown(vendor)
        );
        // Whether it worked is asked of the tool, not read from how the login ended.
        let _ = connecting.login.status();
        connecting.finish()
    })?;
    Ok(done
        .map(|a| format!("{} is connected.", account_name(&a.id)))
        .map_err(|e| whole_line(&e)))
}

fn carry_out(root: &Path, project: &Path, view: &View, act: Do) -> Result<Outcome, String> {
    if let Do::Start(words) = act {
        let made = start_goal(root, project, &words);
        return made.map(|_| Outcome::Seen).map_err(|e| {
            let why = last_line(&plain(e));
            format!("I could not copy the project: {why}. Nothing was changed.")
        });
    }
    if let Do::UseHere(vendor) = act {
        let taken = use_present(root, vendor);
        return taken.map(|_| Outcome::Seen).map_err(|e| whole_line(&e));
    }
    let home = view.home.as_deref().ok_or(NO_ANSWER)?;
    let decide = |decision| OwnerCommand::Decide { decision };
    match act {
        Do::Say(text) => {
            send(home, decide(OwnerDecision::Say { text }))?;
            Ok(Outcome::Sent)
        }
        Do::Stop => send(home, OwnerCommand::Stop).map(|()| Outcome::Seen),
        Do::GoOn => {
            send(home, OwnerCommand::Resume { provider: None })?;
            Ok(Outcome::Seen)
        }
        Do::Read(id) => {
            let words = data::papers(home, &view.instruments, &id);
            words.map(Outcome::Papers).map_err(|e| whole_line(&e))
        }
        Do::OpenPage(port) => {
            let mut open = std::process::Command::new("/usr/bin/open");
            let done = open.arg(address(port)).output();
            done.map(|_| Outcome::Seen).map_err(|e| whole_line(&e))
        }
        Do::End => {
            send(home, decide(OwnerDecision::End))?;
            Ok(Outcome::Seen)
        }
        Do::Leave | Do::SignIn { .. } | Do::UseHere(_) | Do::Start(_) => Ok(Outcome::Seen),
    }
}

fn send(home: &Path, command: OwnerCommand) -> Result<(), String> {
    match send_owner_command(home, command, Utc::now(), ANSWER) {
        Ok(answer) if answer.ok => Ok(()),
        Ok(answer) => Err(answer.message),
        Err(BenchError::ResultUnknown(_)) => Err(NOT_KNOWN.to_string()),
        Err(BenchError::SupervisorSilent(_) | BenchError::SupervisorAlreadyRunning) => {
            Err(NO_ANSWER.to_string())
        }
        Err(e) => Err(whole_line(&plain(e))),
    }
}

#[cfg(test)]
mod tests {
    use hx_core::keeper::GOAL;
    use hx_core::{record_charter, Ledger};

    use super::*;

    #[test]
    fn an_error_fits_into_a_sentence() {
        assert_eq!(
            last_line(&"fatal: no\nThe disk is full.\n\n"),
            "The disk is full"
        );
        assert_eq!(last_line(&""), "");
    }

    /// Also without a supervisor: then the window writes under its lock.
    #[test]
    fn stop_and_go_on_reach_the_goal() {
        let dir = tempfile::tempdir().unwrap();
        let charter = "[goal]\nstatement = \"x\"\ntaste_of = \"owner\"\n[done]\ntext = \"x\"\n\
            [budget]\nowner_minutes_per_week = 30\n";
        let mut ledger = Ledger::open(dir.path()).unwrap();
        record_charter(&mut ledger, GOAL, charter, "owner").unwrap();
        drop(ledger);
        let view = View {
            home: Some(dir.path().to_path_buf()),
            ..View::default()
        };
        let stop = dir.path().join("STOP");
        for (act, is_stopped) in [(Do::Stop, true), (Do::GoOn, false)] {
            let done = carry_out(dir.path(), dir.path(), &view, act);
            assert_eq!(done, Ok(Outcome::Seen));
            assert_eq!(stop.exists(), is_stopped);
        }
    }
}
