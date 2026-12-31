//! The window of `hx`: one goal in one project, one thing on the screen at a time.
//!
//! [`data`] reads, [`screens`] says which screen is shown and draws it. Here is what keys do, and
//! the loop. Whatever may take a while runs on a thread of its own, so the window always answers.

mod bar;
pub mod chat;
pub mod data;
mod names;
mod prose;
pub mod screens;
mod tiles;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::mem::take;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use hx_adapters::accounts::{
    self, choose_keeper, connect, find_present, shown, Account, KeeperChoice, Model, Want, VENDORS,
};
use hx_adapters::ProviderKind;
use hx_bench::common::{plain, BenchError};
use hx_bench::control::{send_owner_command, OwnerCommand, OwnerDecision};
use hx_bench::goal::{is_at_work, open_goal, Opened};
use hx_bench::images::{self, dropped, forget, keep, named, Image, Images};
use hx_bench::notices::{self, end_look, note_look};
use hx_bench::services::address;
use hx_bench::versions::{Changes, Versions};
use hx_core::keeper::{Role, TaskState, TurnTo, Who, GOAL, START};
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::Frame;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use self::chat::{Shown, Streams};
use self::data::View;
use self::names::Names;
use self::prose::prose;
use self::screens::{is_live, name_of, numbered, screen_of, standing, who_with, Offers, Screen};
use crate::composer::Composer;
use crate::desktop::{self, Copied};
use crate::fx::Depth;
use crate::kit::{Cursor, Scroll};
use crate::terminal::{copy_by_terminal, install_panic_hook, tells_keys_apart, Ending, Guard};
use crate::text::{clean, width};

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
/// Two presses of Esc within this time are one: they go back in the talk.
const TWICE: TimeDelta = TimeDelta::seconds(2);
/// How long what a tool said about an account counts, before it is asked again.
const ASK_AGAIN: TimeDelta = TimeDelta::minutes(5);

/// The most cells of the name that the owner gives an account.
const NAME_WIDE: usize = 12;

/// The two commands, of which one counts at a time. This one begins the work.
const START_WORD: &str = "/start";
/// Once it has begun this one stops it, to change the goal.
const GOAL_WORD: &str = "/goal";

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

/// A version, and the one that it is held against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Between {
    pub since: String,
    pub version: String,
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
    /// Whether hx may use this account. With `stop`, what runs on one that is turned off ends.
    Select {
        account: String,
        is_on: bool,
        stop: bool,
    },
    /// What the owner calls this account from now on. An empty name gives its number back.
    Rename {
        account: String,
        name: String,
    },
    /// Signs this account out and forgets it.
    Remove(String),
    /// Asks the tools which models they have.
    AskModels,
    /// Who the keeper is, as [`Want::read`] reads it. `None`: any account.
    Keeper(Option<String>),
    /// The first words of a talk about what the goal is.
    Talk(String),
    /// These words are the goal, and the work begins at once.
    Start(String),
    /// The work on a draft begins.
    Begin {
        /// The goal as the owner sees it.
        goal: String,
        /// What they say with it.
        text: Option<String>,
    },
    /// The work stops and the goal is worked out again, with what they say with it.
    Goal(Option<String>),
    Say(String),
    /// Goes back in the talk: these words stand in place of what the owner said there.
    SayInstead(String, String),
    /// Stops the keeper, and nothing else, until the owner writes.
    Interrupt,
    Stop,
    /// The same once what is at work has ended by itself.
    Finish,
    GoOn,
    /// Reads the files of an instrument.
    Read(String),
    /// Reads what changed between two versions.
    ReadChanges(Between),
    OpenPage(u16),
    /// Whether a notification may call the owner, in every project.
    Notify(bool),
    /// Ends this goal.
    End,
    /// Puts words where the owner can paste them from.
    Copy(String),
    /// Reads what the owner has copied, for [`App::pasted`].
    Paste,
}

/// What stands in front of the screen.
#[derive(Debug, Clone, PartialEq)]
enum Front {
    Nothing,
    /// The panel of Tab while there is no goal, and what is chosen in it.
    Menu(Item),
    /// Something about an account that is not done without an answer.
    Asking(Question),
    /// The account that gets a name, what is typed of it, and what it was when the field was opened.
    Naming(String, String, String),
    /// Who the keeper is: the chosen row, and what is set so far.
    Keeper(KeeperRow, Option<Want>),
    /// What the owner has said, and the id of the chosen entry: they can go back there. `None`: they
    /// stay where they are.
    Back(Option<String>),
    /// The one that they chose, and whether they are about to go back to it.
    Sure(String, bool),
    /// The history of the instruments, the newest first, and the chosen entry.
    History(usize),
    /// The files of the chosen one.
    Papers(String, usize),
    /// What changed between two versions, or why it cannot be read, and what stood in front before.
    /// `None` while it is being read.
    Changes(Between, Option<Rc<Result<Changes, String>>>, Box<Front>),
    /// The whole goal, and what stood in front before.
    Goal(Box<Front>),
    /// The tasks, and what their workers do.
    Workers,
    /// What can be set and done, and what is chosen in it.
    Settings(Item),
}

/// The parts of the window, once an account can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Chat,
    Workers,
    Accounts,
    Settings,
}

const TABS: [Tab; 4] = [Tab::Chat, Tab::Workers, Tab::Accounts, Tab::Settings];

impl Tab {
    fn words(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Workers => "Workers",
            Self::Accounts => "Accounts",
            Self::Settings => "Settings",
        }
    }
}

/// What is at a place of the window, for the mouse.
#[derive(Debug, Clone, PartialEq, Eq)]
enum At {
    /// Something that the owner said, to go back to.
    Prompt(Option<String>),
    /// Whether they do.
    Sure(bool),
    Tab(Tab),
    Task(String),
    /// An account by its id, or [`ADD`].
    Tile(String),
    /// What turns an account on and off.
    Switch(String),
    /// One of [`VENDORS`], to add an account of.
    Vendor(usize),
    /// One of the answers to a [`Question`].
    Answer(usize),
    /// What a key does, where the accounts say it.
    Key(KeyCode),
    /// An entry of the settings, or of the panel that stands in front.
    Item(Item),
    Page(u16),
    /// Where the page will be: a press asks the keeper for one.
    NoPage,
    /// The services that are watched: a press opens the history of the instruments.
    Watching,
    /// What names a version: a press shows what changed in it.
    Result(Between),
    /// Text that can be marked and copied.
    Text,
    /// Where the goal stands beside the talk, or is named above the field.
    Goal,
    /// The key that begins the work.
    Start,
    /// The key that puts [`GOAL_WORD`] into the field.
    GoalWord,
    /// A file that is offered after an `@`.
    Name(String),
}

/// Where an entry begins among the lines, and whether it has more to show.
struct Start {
    id: String,
    line: usize,
    is_cut: bool,
    /// The ids of the steps that are folded into it.
    holds: Vec<String>,
}

/// A text that grows at its end. The owner sees the end, until they go up in it.
#[derive(Debug, Clone, Copy, Default)]
struct Tail {
    /// How many lines are below the ones in sight.
    back: usize,
    lines: usize,
}

impl Tail {
    fn by(&mut self, up: isize) {
        self.back = self.back.saturating_add_signed(up);
    }

    /// How many lines are above those in sight. What comes meanwhile moves nothing that is read.
    fn fit(&mut self, lines: usize, room: usize) -> usize {
        if self.back > 0 {
            self.back += lines.saturating_sub(self.lines);
        }
        self.lines = lines;
        let most = lines.saturating_sub(room);
        self.back = self.back.min(most);
        most - self.back
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Back,
    Stop,
    Finish,
    GoOn,
    Page,
    NoPage,
    Result,
    Instruments,
    Goal,
    Notifications,
    Keeper,
    SomethingNew,
    LeaveAtWork,
    Leave,
}

impl Item {
    fn words(self) -> &'static str {
        match self {
            Self::Back => "Go back",
            Self::Stop => "Stop",
            Self::Finish => "Let the work finish, then stop",
            Self::GoOn => "Go on",
            Self::Page => "Open the dashboard",
            Self::NoPage => "Ask for a dashboard",
            Self::Result => "Read the last result",
            Self::Instruments => "Instruments",
            Self::Goal => "Goal",
            Self::Notifications => "Notifications",
            Self::Keeper => "Keeper",
            Self::SomethingNew => "End this, start something new",
            Self::LeaveAtWork => "Leave, work goes on",
            Self::Leave => "Leave",
        }
    }
}

/// What stands in the field for the owner to change and send. No page is ever made without it.
const WANTS_PAGE: &str =
    "Build me a dashboard: a web page that shows how it is going. Keep it up to date.";

/// The tile after the last account.
const ADD: &str = "add";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asks {
    Remove,
    /// Agents are at work with it: what becomes of them.
    TurnOff,
}

impl Asks {
    fn answers(self) -> usize {
        match self {
            Self::Remove => 2,
            Self::TurnOff => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Question {
    asks: Asks,
    /// The id of the account.
    of: String,
    /// The answer that is chosen.
    at: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeeperRow {
    Account,
    Model,
    Effort,
}

const KEEPER_ROWS: [KeeperRow; 3] = [KeeperRow::Account, KeeperRow::Model, KeeperRow::Effort];

/// Who brought the accounts to the front. Only an owner who opened them has a place to go back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Hx,
    Owner,
}

/// What a tool said about an account. It is kept nowhere else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Asked {
    /// `None` while the tool is being asked.
    done_at: Option<DateTime<Utc>>,
    address: Option<String>,
}

/// The owner is putting something they said in other words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rewording {
    /// The id of the message, or the goal.
    of: String,
    /// What stood in the field before.
    before: String,
}

/// What is typed of the command that counts now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    /// The beginning of it.
    Part,
    /// All of it, and what stands behind it.
    Whole(String),
}

/// The words behind this command. `None`: it is not typed, or not as a word of its own.
fn behind(word: &str, typed: &str) -> Option<String> {
    let rest = typed.strip_prefix(word)?;
    let is_it = rest.is_empty() || rest.starts_with(char::is_whitespace);
    is_it.then(|| rest.trim().to_string())
}

/// The lines of a goal, and whether each is new since the owner last wrote.
type GoalLines = Rc<Vec<(Line<'static>, bool)>>;

/// What Up has brought back into the field.
struct Recalled {
    /// How many of the owner's words are newer.
    newer: usize,
    text: String,
    /// What stood in the field before.
    draft: String,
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
    /// The images that are named in what is typed, by their numbers there.
    images: Images,
    /// How often what was copied is being read, to go into the field.
    pastes: usize,
    names: Names,
    /// Something that the owner said before stands in the field.
    recalled: Option<Recalled>,
    /// The width of the box on the last frame: Up and Down go by the lines that are seen.
    box_width: usize,
    /// What is on its way. It comes back when it does not arrive.
    sent: String,
    rewording: Option<Rewording>,
    /// The same for what is on its way.
    sent_rewording: Option<Rewording>,
    /// When Esc was last pressed and nothing else since.
    esc_at: Option<DateTime<Utc>>,
    /// The keeper is to be stopped as soon as what is under way is done.
    stops_next: bool,
    /// The key for a new line, as this terminal has it.
    pub new_line: &'static str,
    front: Front,
    /// The page of the keeper was opened from the chat, and leads back there.
    picks_from_chat: bool,
    /// The accounts stay in front until the owner goes on: there may be more than one to add.
    at_accounts: Option<By>,
    /// The sign-ins of this computer are being looked for.
    looks: bool,
    /// The tile that is chosen, and the vendor in the free one.
    chosen: Cursor,
    vendor: usize,
    /// How many tiles stand beside each other on the last frame.
    across: usize,
    /// The accounts that are on their way out, with what they are called. It can take minutes, and all
    /// else goes on.
    removing: BTreeMap<String, String>,
    /// An account that was just connected: the next view has it.
    go_to: Option<String>,
    /// What each tool answered. `None`: nothing of use.
    models: BTreeMap<&'static str, Option<Vec<Model>>>,
    /// By the id of the account.
    asked: BTreeMap<String, Asked>,
    /// Those that were signed in here and whose tool has not said yet whose they are. The name that it
    /// had before comes back then.
    is_new: BTreeSet<String>,
    scroll: Scroll,
    /// What the keeper does, as its tool tells it.
    streams: Streams,
    /// All that the steps printed is shown, and not only the first lines.
    shown: Shown,
    /// The lines of what is over, by the id of the entry, and for which width they are.
    lines: BTreeMap<String, Vec<Line<'static>>>,
    lines_for: (usize, bool),
    tail: Tail,
    starts: Vec<Start>,
    /// The entry that stays in sight on the next frame.
    keep: Option<String>,
    /// The task that is looked at.
    task: Cursor,
    /// What is where, on the last frame.
    places: Vec<(Rect, At)>,
    /// Where the text is that can be marked, and how many of its lines are above it.
    seen: (Rect, usize),
    /// From where to where the owner marks something, by line and column of the text.
    mark: Option<((usize, u16), (usize, u16))>,
    /// Where the work would start.
    start: String,
    /// It is being read anew for an owner who types the command.
    reads_start: bool,
    /// The draft of the goal as it was when the owner last wrote.
    draft_before: Option<String>,
    /// The goal as lines, and for which width they are.
    goal_lines: Option<(usize, GoalLines)>,
    /// How far the goal beside the talk is scrolled, and whether it has changed since the last frame.
    goal_scroll: Scroll,
    has_goal_moved: bool,
    /// What is under way.
    busy: Option<String>,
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
            images: Images::new(),
            pastes: 0,
            names: Names::default(),
            recalled: None,
            box_width: 0,
            sent: String::new(),
            rewording: None,
            sent_rewording: None,
            esc_at: None,
            stops_next: false,
            new_line: "ctrl+j",
            front: Front::Nothing,
            picks_from_chat: false,
            at_accounts: None,
            looks: false,
            chosen: Cursor::default(),
            vendor: 0,
            across: 1,
            removing: BTreeMap::new(),
            go_to: None,
            models: BTreeMap::new(),
            asked: BTreeMap::new(),
            is_new: BTreeSet::new(),
            scroll: Scroll::default(),
            streams: Streams::default(),
            shown: Shown::Talk,
            lines: BTreeMap::new(),
            lines_for: (0, false),
            tail: Tail::default(),
            starts: Vec::new(),
            keep: None,
            task: Cursor::default(),
            places: Vec::new(),
            seen: (Rect::default(), 0),
            mark: None,
            start: String::new(),
            reads_start: false,
            draft_before: None,
            goal_lines: None,
            goal_scroll: Scroll::default(),
            has_goal_moved: false,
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
        if self.view.home != view.home {
            self.lines.clear();
            self.tail = Tail::default();
        } else if let Front::History(chosen) | Front::Papers(_, chosen) = &mut self.front {
            // The newest stands first, so a new one moves the others.
            let before = self.view.instruments.len();
            *chosen += view.instruments.len().saturating_sub(before);
        }
        let of = |v: &View, id: &str| {
            let mut all = v.accounts.iter().chain(&v.others);
            all.find(|a| a.id == id).map(|a| a.signed_in_at)
        };
        // After another sign-in it can be somebody else.
        let old = &self.view;
        self.asked.retain(|id, _| of(old, id) == of(&view, id));
        // The lines that are kept say names too.
        let names = |v: &View| {
            let all = v.accounts.iter().chain(&v.others);
            all.filter_map(|a| Some((a.id.clone(), a.full_name()?)))
                .collect::<BTreeMap<_, _>>()
        };
        if names(old) != names(&view) {
            self.lines.clear();
        }
        let last = |v: &View| {
            let mut said = v.messages.iter().rev();
            said.find(|m| m.who == Who::Owner).map(|m| m.id.clone())
        };
        let is_other = old.home != view.home;
        if is_other || old.turns.len() != view.turns.len() {
            // Opened again it is held against the goal that was in force.
            self.draft_before = view.goal.clone().filter(|_| view.is_again());
            self.goal_scroll = Scroll::default();
        } else if last(old) != last(&view) {
            self.draft_before = old.draft.clone();
        }
        self.has_goal_moved |= old.draft != view.draft;
        self.goal_lines = None;
        // A goal that is over takes its pages with it.
        let has_ended = old.goal.is_some() && is_other;
        self.view = view;
        self.has_view = true;
        self.fault = None;
        if screen_of(&self.view) == Screen::Accounts {
            self.at_accounts = Some(By::Hx);
        }
        let is_part = matches!(
            self.front,
            Front::Workers
                | Front::History(_)
                | Front::Papers(..)
                | Front::Changes(..)
                | Front::Goal(_)
                | Front::Settings(_)
                | Front::Back(_)
                | Front::Sure(..)
        );
        if is_part && (has_ended || !self.has_parts()) {
            self.front = Front::Nothing;
        }
        // What was asked about has ended meanwhile.
        if let Front::Asking(Question { asks, of, .. }) = &self.front {
            let is_there = self.account(of).is_some();
            let is_at_work = who_with(&self.view, of).is_some();
            if !is_there || *asks == Asks::TurnOff && !is_at_work {
                self.front = Front::Nothing;
            }
        }
        if let Front::Naming(of, ..) = &self.front {
            if self.account(of).is_none_or(|a| a.removal.is_some()) {
                self.front = Front::Nothing;
            }
        }
        let is_new = |a: &&Account| Some(&a.id) == self.go_to.as_ref();
        // Not while a name is typed or something is asked: that stands in the chosen tile.
        let is_open = matches!(self.front, Front::Naming(..) | Front::Asking(_));
        if !is_open && self.all_accounts().any(|a| is_new(&a)) {
            self.chosen.select(self.go_to.take().unwrap_or_default());
        }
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

    /// What changed, unless the owner looks at something else by now.
    pub fn show_changes(&mut self, of: &Between, read: Result<Changes, String>) {
        if let Front::Changes(now, there, _) = &mut self.front {
            if now == of {
                *there = Some(Rc::new(read));
            }
        }
    }

    /// While `looks`, the sign-ins of this computer are being looked for.
    pub fn show_looking(&mut self, looks: bool) {
        self.looks = looks;
    }

    pub fn show_models(&mut self, vendor: ProviderKind, models: Option<Vec<Model>>) {
        let has_none = models.is_none();
        self.models.insert(vendor.as_str(), models);
        if has_none && matches!(self.front, Front::Keeper(..)) {
            let words = format!("{} did not tell me its models.", shown(vendor));
            self.say(words, false);
        }
    }

    /// Whether it has to be read again where the work would start: the owner begins to type the command,
    /// and the project may have changed during the talk.
    pub fn wants_start(&mut self) -> bool {
        // Only the first start copies the project.
        let is_first = !self.view.has_begun() && !self.view.is_again();
        let is_typed = is_first && self.command().is_some();
        !std::mem::replace(&mut self.reads_start, is_typed) && is_typed
    }

    /// The command that counts now, and the other one.
    fn commands(&self) -> (&'static str, &'static str) {
        match self.view.has_begun() {
            false => (START_WORD, GOAL_WORD),
            true => (GOAL_WORD, START_WORD),
        }
    }

    /// What is typed of the command that counts now.
    fn command(&self) -> Option<Command> {
        let typed = self.composer.text().trim();
        if !typed.starts_with('/') || !self.has_field() {
            return None;
        }
        let (word, _) = self.commands();
        match behind(word, typed) {
            Some(words) => Some(Command::Whole(words)),
            None => word.starts_with(typed).then_some(Command::Part),
        }
    }

    /// Whether the page of the goal names the word that changes it.
    fn offers_goal_word(&self) -> bool {
        self.view.has_begun() && self.rewording.is_none()
    }

    /// Puts that word into the field, before what the owner has begun to write, and does no more.
    fn put_goal_word(&mut self) {
        self.open(Tab::Chat);
        let words = match self.command() {
            Some(Command::Whole(_)) => return,
            Some(Command::Part) => "",
            None => self.composer.text(),
        };
        self.fill(&format!("{GOAL_WORD} {words}"));
    }

    /// Whether the files of the project have to be read now: the owner begins to name one.
    pub fn wants_files(&mut self) -> bool {
        let is_typed = self.is_field_in_front() && self.composer.at_word().is_some();
        is_typed && self.names.wants(self.now)
    }

    pub fn show_files(&mut self, files: Vec<String>) {
        self.names.take_in(files, self.now);
    }

    fn is_field_in_front(&self) -> bool {
        self.front == Front::Nothing && self.has_field()
    }

    /// The keys of the list of files, while there is one.
    fn names_key(&mut self, key: KeyEvent) -> bool {
        if self.names.fit.is_empty() || !key.modifiers.is_empty() {
            return false;
        }
        let Names { fit, chosen, .. } = &mut self.names;
        match key.code {
            KeyCode::Up => chosen.step(fit, -1),
            KeyCode::Down => chosen.step(fit, 1),
            KeyCode::Tab | KeyCode::Enter => {
                let name = chosen.id().unwrap_or_default().to_string();
                self.take_name(&name);
            }
            KeyCode::Esc => self.names.close(self.composer.at_word()),
            _ => return false,
        }
        self.esc_at = None;
        true
    }

    fn take_name(&mut self, name: &str) {
        self.composer.fill_at_word(name);
        self.names.follow(None, false);
    }

    /// The accounts in sight whose tools have to be asked now. They count as asked then.
    pub fn to_ask(&mut self) -> Vec<Account> {
        let all: Vec<&Account> = match self.screen() {
            Some(Screen::Accounts) => self.all_accounts().collect(),
            // How much is left stands beside the talk.
            Some(Screen::Talk | Screen::Work) => self.view.accounts.iter().collect(),
            _ => return Vec::new(),
        };
        let now = self.now;
        let is_due = |a: &&Account| match self.asked.get(&a.id) {
            None => true,
            Some(asked) => asked.done_at.is_some_and(|at| at + ASK_AGAIN <= now),
        };
        let due = all.into_iter().filter(|a| a.signed_in).filter(is_due);
        let due: Vec<Account> = due.cloned().collect();
        for account in &due {
            self.asked.entry(account.id.clone()).or_default().done_at = None;
        }
        due
    }

    /// A tool has answered. Without an address the last one stays.
    pub fn show_address(&mut self, id: &str, address: Option<String>) {
        if address.is_some() {
            self.is_new.remove(id);
        }
        let asked = self.asked.entry(id.to_string()).or_default();
        asked.done_at = Some(self.now);
        asked.address = address.or(asked.address.take());
    }

    /// The owner has signed in.
    pub fn connected(&mut self, account: &Account) {
        // It may be somebody else now.
        self.asked.remove(&account.id);
        self.is_new.insert(account.id.clone());
        self.go_to = Some(account.id.clone());
        self.say(format!("{} is connected.", name_of(account)), true);
    }

    pub fn say(&mut self, words: String, is_good: bool) {
        self.note = Some(words);
        self.note_ends = is_good.then(|| self.now + GOOD_NEWS);
    }

    /// A decision is on its way.
    pub fn begin(&mut self, act: &Do) {
        if let Do::Remove(id) = act {
            self.removing.insert(id.clone(), self.view.name_of(id));
            return;
        }
        self.busy = Some(match act {
            // It goes on from the versions that are there.
            Do::Begin { .. } if self.view.is_again() => "One moment".to_string(),
            Do::Start(_) | Do::Begin { .. } => "Copying the project".to_string(),
            Do::Stop | Do::Interrupt | Do::Goal(_) => "Stopping".to_string(),
            _ => "One moment".to_string(),
        });
    }

    /// The switch shows at once what is on record since a moment.
    pub fn turn(&mut self, id: &str, is_on: bool) {
        let v = &mut self.view;
        let (from, to) = match is_on {
            true => (&mut v.others, &mut v.accounts),
            false => (&mut v.accounts, &mut v.others),
        };
        if let Some(at) = from.iter().position(|a| a.id == id) {
            let mut account = from.remove(at);
            account.selected = is_on;
            to.push(account);
            to.sort_by_key(|a| accounts::place(&a.id));
        }
    }

    /// The same for a name. Its tool is asked whose it is, so that the name can be remembered.
    pub fn renamed(&mut self, id: &str, name: String) {
        let v = &mut self.view;
        let mut all = v.accounts.iter_mut().chain(&mut v.others);
        if let Some(account) = all.find(|a| a.id == id) {
            account.name = Some(name);
        }
        self.lines.clear();
        let asked = self.asked.entry(id.to_string()).or_default();
        asked.done_at = Some(DateTime::UNIX_EPOCH);
    }

    /// The same for the notifications.
    pub fn turn_notifications(&mut self, on: bool) {
        self.view.is_quiet = !on;
    }

    /// An account is gone, or it is not and this is why.
    pub fn removed(&mut self, id: &str, failed: Option<String>) {
        let name = self.removing.remove(id);
        let name = name.unwrap_or_else(|| numbered(id));
        match failed {
            Some(why) => self.say(why, false),
            None => self.say(format!("{name} is removed."), true),
        }
    }

    /// It is carried out, or it failed. What was typed for it then stands before what was typed
    /// since.
    pub fn end(&mut self, failed: Option<String>) {
        self.busy = None;
        let sent = take(&mut self.sent);
        let rewording = self.sent_rewording.take();
        let Some(why) = failed else {
            // These are with the goal now, and their numbers lead there.
            named(&sent).for_each(|n| drop(self.images.remove(&n)));
            // What stood in the field before is there again.
            if let Some(rewording) = rewording {
                self.put_before(&rewording.before);
            }
            return;
        };
        self.put_before(&sent);
        match rewording {
            // It is still meant for the same place, unless the owner went to another one meanwhile.
            Some(failed) if self.rewording.is_none() => self.rewording = Some(failed),
            Some(failed) => self.put_before(&failed.before),
            None => {}
        }
        self.say(why, false);
    }

    /// Puts words into the field, before what was typed since. While the field holds other words,
    /// meant for another place, they wait behind those.
    fn put_before(&mut self, words: &str) {
        if words.is_empty() {
            return;
        }
        let all = |since: &str| format!("{words}\n{since}").trim_end().to_string();
        if let Some(open) = &mut self.rewording {
            open.before = all(&open.before);
            return;
        }
        // What Up has brought back is not what they typed.
        let recalled = self.recalled.take();
        let recalled = recalled.filter(|r| r.text == self.composer.text());
        let all = match recalled {
            Some(recalled) => all(&recalled.draft),
            None => all(self.composer.text()),
        };
        self.fill(&all);
    }

    /// Puts a whole text into the field. A name at its end is not being typed.
    fn fill(&mut self, text: &str) {
        self.composer = Composer::with(text);
        self.names.close(self.composer.at_word());
    }

    /// What the owner asked for while something else was under way.
    pub fn waiting(&mut self) -> Option<Do> {
        if self.busy.is_some() || !take(&mut self.stops_next) {
            return None;
        }
        screens::keeper_at_work(&self.view).map(|_| Do::Interrupt)
    }

    /// `None` before the first view.
    fn screen(&self) -> Option<Screen> {
        if !self.has_view {
            return None;
        }
        Some(match self.at_accounts {
            Some(_) => Screen::Accounts,
            None => screen_of(&self.view),
        })
    }

    /// Whether the window has parts. Before that it asks which accounts it may use.
    fn has_parts(&self) -> bool {
        let is_asked =
            screen_of(&self.view) == Screen::Accounts || self.at_accounts == Some(By::Hx);
        self.has_view && (self.view.goal.is_some() || !is_asked)
    }

    fn tab(&self) -> Tab {
        // What changed belongs to where it was opened.
        let front = match &self.front {
            Front::Changes(_, _, before) | Front::Goal(before) => before,
            front => front,
        };
        match front {
            _ if self.at_accounts.is_some() => Tab::Accounts,
            Front::Workers => Tab::Workers,
            Front::Settings(_) | Front::Keeper(..) | Front::History(_) | Front::Papers(..) => {
                Tab::Settings
            }
            _ => Tab::Chat,
        }
    }

    fn open(&mut self, tab: Tab) {
        self.at_accounts = None;
        if let Front::Keeper(_, want) = &self.front {
            if *want != self.view.keeper.as_deref().and_then(Want::read) {
                self.say("The keeper was not changed.".to_string(), true);
            }
        }
        (self.scroll, self.tail, self.mark) = (Scroll::default(), Tail::default(), None);
        self.front = match tab {
            Tab::Chat => Front::Nothing,
            Tab::Workers => Front::Workers,
            Tab::Accounts => {
                self.at_accounts = Some(By::Owner);
                self.choose_tile(None);
                Front::Nothing
            }
            Tab::Settings => Front::Settings(self.settings()[0]),
        };
    }

    /// The history of the instruments is a page of the settings.
    fn open_history(&mut self) {
        self.open(Tab::Settings);
        self.front = Front::History(0);
    }

    /// The whole goal, over what is in front. From there Esc leads back.
    fn open_goal(&mut self) {
        if self.view.goal.is_some() && !matches!(self.front, Front::Goal(_)) {
            let before = std::mem::replace(&mut self.front, Front::Nothing);
            self.front = Front::Goal(Box::new(before));
            self.scroll = Scroll::default();
        }
    }

    /// The goal as it stands: of a draft what the keeper has written down.
    fn goal_text(&self) -> Option<&str> {
        let v = &self.view;
        let text = if v.is_draft { &v.draft } else { &v.goal };
        text.as_deref()
    }

    /// The same as lines of this width.
    fn goal_lines(&mut self, width: usize) -> GoalLines {
        if let Some((of, lines)) = &self.goal_lines {
            if *of == width {
                return lines.clone();
            }
        }
        let lines = prose(self.goal_text().unwrap_or_default(), width);
        // Without a goal to hold it against nothing is new.
        let before = self.draft_before.as_deref().filter(|_| self.view.is_draft);
        let before = before.map(|text| {
            let lines = prose(text, width).into_iter();
            lines.map(|l| l.to_string()).collect::<BTreeSet<_>>()
        });
        let is_new = |line: &Line| {
            let line = line.to_string();
            let before = before.as_ref();
            !line.trim().is_empty() && before.is_some_and(|before| !before.contains(&line))
        };
        let lines = lines.into_iter().map(|line| {
            let is_new = is_new(&line);
            (line, is_new)
        });
        let mut lines: Vec<_> = lines.collect();
        if self.view.is_draft_cut {
            // It is no part of the goal, and is not started with it.
            let rest = prose(
                "The rest is too long: it is not shown and not started.",
                width,
            );
            let rest = std::iter::once(Line::default()).chain(rest);
            lines.extend(rest.map(|line| (line, false)));
        }
        let lines: GoalLines = Rc::new(lines);
        self.goal_lines = Some((width, lines.clone()));
        lines
    }

    fn open_changes(&mut self, of: Between) -> Option<Do> {
        let before = std::mem::replace(&mut self.front, Front::Nothing);
        self.front = Front::Changes(of.clone(), None, Box::new(before));
        self.scroll = Scroll::default();
        Some(Do::ReadChanges(of))
    }

    /// The last version that a task left, and the one that its work began with.
    fn left_by(&self, task: &str) -> Option<Between> {
        let mut all = self.view.versions.iter().rev();
        let last = all.find(|v| v.task == task)?;
        Some(Between {
            since: last.from.clone().unwrap_or(START.to_string()),
            version: last.id.clone(),
        })
    }

    /// The part after this one, or before it.
    fn turn_tab(&mut self, by: isize) {
        let at = TABS.iter().position(|t| *t == self.tab()).unwrap_or(0);
        let at = (at as isize + by).rem_euclid(TABS.len() as isize);
        self.open(TABS[at as usize]);
    }

    /// Reads what the agents have done since the last time.
    pub fn look(&mut self) {
        let is_there = self.front == Front::Workers;
        if is_there {
            self.follow_tasks();
        }
        let task = self.task.id().filter(|_| is_there);
        self.streams.look(&self.view, task, self.now);
    }

    /// The talk as lines of this width.
    fn talk_lines(&mut self, width: usize) -> Vec<Line<'static>> {
        let mut entries = chat::entries(&self.view, &self.streams);
        // While the owner puts something in other words, only what stays is shown.
        if let Some(rewording) = &self.rewording {
            let place = |of: &str| entries.iter().position(|e| e.is(of));
            // A goal that came out of a talk stands where the last one ends.
            let last_start = || entries.iter().rposition(|e| e.is(chat::START_ID));
            let start = || last_start().filter(|_| rewording.of == GOAL);
            let from = place(&rewording.of).or_else(|| Some(start()? + 1));
            entries.truncate(from.unwrap_or(entries.len()));
        }
        if self.shown == Shown::Talk {
            entries = chat::folded(&self.view, entries);
        }
        let is_whole = self.shown == Shown::Whole;
        let kept = (&mut self.lines, &mut self.lines_for);
        let (lines, starts) = lines_of(&entries, &self.view, width, is_whole, kept);
        self.starts = starts;
        lines
    }

    fn task_lines(&mut self, id: &str, width: usize) -> Vec<Line<'static>> {
        let Some(task) = self.view.tasks.iter().find(|t| t.id == id) else {
            return Vec::new();
        };
        let entries = chat::entries_of(&self.view, &self.streams, task);
        let is_whole = self.shown == Shown::Whole;
        let kept = (&mut self.lines, &mut self.lines_for);
        let (lines, starts) = lines_of(&entries, &self.view, width, is_whole, kept);
        self.starts = starts;
        lines
    }

    /// The ids of the tasks: at work, waiting, and then those that are over, the newest first.
    fn follow_tasks(&mut self) -> Vec<String> {
        let rank = |t: &hx_core::keeper::Task| match t.state {
            TaskState::Running => 0,
            TaskState::Open => 1,
            _ => 2,
        };
        let (mut all, mut over): (Vec<_>, Vec<_>) =
            self.view.tasks.iter().partition(|t| rank(t) < 2);
        all.sort_by_key(|t| rank(t));
        over.reverse();
        all.extend(over);
        let ids: Vec<String> = all.into_iter().map(|t| t.id.clone()).collect();
        self.task.follow(&ids);
        ids
    }

    /// Before the steps fold or unfold: the first one in sight that has more to show stays there,
    /// or else the first one that begins there. At the end the end stays.
    fn keep_place(&mut self) {
        let (area, above) = self.seen;
        let end = above + usize::from(area.height);
        let in_sight = || {
            let starts = self.starts.iter();
            starts.filter(move |s| (above..end).contains(&s.line))
        };
        // In the middle of a long one none begins.
        let around = || self.starts.iter().rev().find(|s| s.line <= above);
        let place = in_sight().find(|s| s.is_cut).or(in_sight().next());
        let place = place.or_else(around);
        let id = place.map(|s| s.id.clone());
        self.keep = id.filter(|_| self.tail.back > 0);
    }

    /// Where that one begins now.
    fn kept_place(&mut self) -> Option<usize> {
        let id = self.keep.take()?;
        let mut starts = self.starts.iter();
        let is_there = |s: &&Start| s.id == id || s.holds.contains(&id);
        starts.find(is_there).map(|s| s.line)
    }

    /// What the owner marks, from its first place to its last.
    fn marked(&self) -> Option<((usize, u16), (usize, u16))> {
        self.mark.map(|(a, b)| (a.min(b), a.max(b)))
    }

    /// The mouse: the wheel scrolls, a click opens, and what is marked is copied.
    pub fn mouse(&mut self, mouse: MouseEvent) -> Option<Do> {
        let at = Position::new(mouse.column, mouse.row);
        let (area, above) = self.seen;
        let place = || {
            let within = |at: u16, from: u16, to: u16| {
                let last = to.saturating_sub(1);
                at.min(last).saturating_sub(from)
            };
            let x = within(at.x, area.x, area.right());
            let y = within(at.y, area.y, area.bottom());
            (above + usize::from(y), x)
        };
        let mut places = self.places.iter();
        let is_goal = places.any(|(there, what)| *what == At::Goal && there.contains(at));
        match mouse.kind {
            MouseEventKind::ScrollUp if is_goal => self.goal_scroll.by(-3),
            MouseEventKind::ScrollDown if is_goal => self.goal_scroll.by(3),
            MouseEventKind::ScrollUp => self.wheel(3),
            MouseEventKind::ScrollDown => self.wheel(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                self.mark = None;
                let hit = self.places.iter().find(|(there, _)| there.contains(at));
                match hit.map(|(_, what)| what.clone())? {
                    At::Tab(tab) => self.open(tab),
                    At::Task(id) => {
                        let is_again = self.front == Front::Workers && self.task.id() == Some(&id);
                        if let Some(of) = self.left_by(&id).filter(|_| is_again) {
                            return self.open_changes(of);
                        }
                        if self.front != Front::Workers {
                            self.open(Tab::Workers);
                        }
                        self.task.select(id);
                        self.tail = Tail::default();
                    }
                    At::Tile(id) => {
                        (self.note, self.note_ends) = (None, None);
                        self.choose_tile(Some(id));
                    }
                    At::Switch(id) => {
                        self.choose_tile(Some(id));
                        return self.press_key(KeyCode::Char(' '));
                    }
                    At::Vendor(vendor) => {
                        self.vendor = vendor;
                        return self.press_key(KeyCode::Enter);
                    }
                    At::Answer(at) => {
                        if let Front::Asking(question) = &mut self.front {
                            question.at = at;
                        }
                        return self.press_key(KeyCode::Enter);
                    }
                    At::Key(code) => return self.press_key(code),
                    At::Item(item) if matches!(self.front, Front::Menu(_)) => {
                        if self.front == Front::Menu(item) {
                            return self.press_key(KeyCode::Enter);
                        }
                        self.front = Front::Menu(item);
                    }
                    At::Item(item) if self.front == Front::Settings(item) => {
                        if self.busy.is_some() {
                            return None;
                        }
                        return self.choose(item);
                    }
                    At::Item(item) => self.front = Front::Settings(item),
                    At::Prompt(of) if self.front == Front::Back(of.clone()) => {
                        return self.press_key(KeyCode::Enter);
                    }
                    At::Prompt(of) => self.front = Front::Back(of),
                    At::Sure(goes) => {
                        let Front::Sure(of, now) = self.front.clone() else {
                            return None;
                        };
                        if goes == now {
                            return self.press_key(KeyCode::Enter);
                        }
                        self.front = Front::Sure(of, goes);
                    }
                    At::Page(port) => return Some(Do::OpenPage(port)),
                    At::NoPage => self.ask_for_page(),
                    At::Watching => self.open_history(),
                    At::Result(of) => return self.open_changes(of),
                    At::Text => self.mark = Some((place(), place())),
                    At::Name(name) => self.take_name(&name),
                    At::Goal => self.open_goal(),
                    // What is typed stays in the field.
                    At::Start if self.busy.is_none() => {
                        return match self.has_no_keeper() {
                            true => self.pick_keeper(true),
                            false => self.begins(None),
                        }
                    }
                    At::Start => {}
                    At::GoalWord => self.put_goal_word(),
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let to = place();
                if let Some(mark) = &mut self.mark {
                    mark.1 = to;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let is_click = self.mark.is_some_and(|(from, to)| from == to);
                if is_click {
                    self.mark = None;
                }
                let words = self.marked_words()?;
                self.say("Copied.".to_string(), true);
                return Some(Do::Copy(words));
            }
            _ => {}
        }
        None
    }

    fn press_key(&mut self, code: KeyCode) -> Option<Do> {
        self.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn marked_words(&mut self) -> Option<String> {
        let (from, to) = self.marked()?;
        let width = usize::from(self.seen.0.width);
        let task = self.task.id().unwrap_or_default().to_string();
        let lines = match self.front {
            Front::Workers => self.task_lines(&task, width),
            _ => self.talk_lines(width),
        };
        let lines = lines
            .iter()
            .enumerate()
            .skip(from.0)
            .take(to.0 + 1 - from.0);
        let words = lines.map(|(y, line)| {
            let start = if y == from.0 { from.1 } else { 0 };
            let end = if y == to.0 { to.1 + 1 } else { u16::MAX };
            between(&line.to_string(), start.into(), end.into())
        });
        let words: Vec<String> = words.collect();
        Some(words.join("\n")).filter(|w| !w.trim().is_empty())
    }

    fn wheel(&mut self, up: isize) {
        match self.front {
            Front::Nothing | Front::Workers | Front::Back(_) | Front::Sure(..)
                if self.at_accounts.is_none() =>
            {
                self.tail.by(up)
            }
            Front::Nothing if self.scroll.max == 0 => {
                let code = if up > 0 { KeyCode::Up } else { KeyCode::Down };
                self.step_tile(code);
            }
            // What is said about an account has a line or two of room.
            Front::Nothing => self.scroll.by(-up.signum()),
            _ => self.scroll.by(-up),
        }
    }

    fn before_drawing(&mut self) {
        if self.note_ends.is_some_and(|t| t <= self.now) {
            (self.note, self.note_ends) = (None, None);
        }
        let is_hidden = !self.is_field_in_front();
        self.names.follow(self.composer.at_word(), is_hidden);
        let does = self.offered().filter(|_| self.front == Front::Nothing);
        if does != self.in_sight.0 {
            self.in_sight = (does, self.now);
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        self.before_drawing();
        screens::draw(self, frame.buffer_mut());
    }

    /// What Enter on the empty field does on the screen in front.
    fn offered(&self) -> Option<Do> {
        match self.screen()? {
            Screen::Accounts => None,
            _ => match standing(&self.view, self.now).offers? {
                Offers::GoOn => Some(Do::GoOn),
                Offers::SignIn(id) => Some(Do::SignIn {
                    vendor: self.view.accounts.iter().find(|a| a.id == id)?.vendor,
                    account: Some(id),
                }),
                // That is a page of the window.
                Offers::PickKeeper => None,
            },
        }
    }

    /// The keeper that was picked cannot serve, and nobody else answers: Enter picks another one.
    fn has_no_keeper(&self) -> bool {
        // The word that stops the work asks nobody, as long as no words are behind it.
        let is_alone = match self.command() {
            Some(Command::Part) => true,
            Some(Command::Whole(words)) => words.is_empty(),
            None => false,
        };
        let asks_nobody = is_alone && self.view.has_begun() && self.rewording.is_none();
        // While the work ends the sentence says that, and not that the keeper is out.
        let v = &self.view;
        let picks = || match v.is_finishing {
            true => screens::keeper_out(v, self.now).is_some(),
            false => standing(v, self.now).offers == Some(Offers::PickKeeper),
        };
        self.has_field() && !asks_nobody && picks()
    }

    fn pick_keeper(&mut self, from_chat: bool) -> Option<Do> {
        self.picks_from_chat = from_chat;
        let set = self.view.keeper.as_deref().and_then(Want::read);
        self.front = Front::Keeper(KeeperRow::Account, set);
        Some(Do::AskModels)
    }

    /// What the settings hold.
    fn settings(&self) -> Vec<Item> {
        let mut items = vec![Item::Keeper];
        // Before the start there is only the talk, and Esc stops that.
        if self.view.stopped {
            items.push(Item::GoOn);
        } else if self.view.has_begun() {
            if self.view.is_finishing {
                items.push(Item::GoOn);
            }
            items.push(Item::Stop);
            // With nothing at work it would be the same.
            if !self.view.is_finishing && self.view.is_at_work() {
                items.push(Item::Finish);
            }
        }
        if self.view.port.is_some() {
            items.push(Item::Page);
        } else if self.can_ask_for_page() {
            items.push(Item::NoPage);
        }
        if screens::given(&self.view).is_some() {
            items.push(Item::Result);
        }
        if !self.view.instruments.is_empty() {
            items.push(Item::Instruments);
        }
        if self.goal_text().is_some() {
            items.push(Item::Goal);
        }
        items.push(Item::Notifications);
        if self.view.goal.is_some() {
            items.push(Item::SomethingNew);
        }
        // A call from before a `/goal` goes on too.
        let goes_on = self.view.has_begun() || self.view.running && self.view.has_call();
        items.push(match goes_on && !self.view.stopped {
            true => Item::LeaveAtWork,
            false => Item::Leave,
        });
        items
    }

    fn menu_items(&self) -> Vec<Item> {
        vec![Item::Back, Item::Leave]
    }

    fn instruments_word(&self) -> &'static str {
        let mut history = self.view.instruments.windows(2);
        match history.any(|two| two[0].name != two[1].name) {
            true => "Instruments",
            false => "Instrument",
        }
    }

    fn all_accounts(&self) -> impl Iterator<Item = &Account> {
        self.view.accounts.iter().chain(&self.view.others)
    }

    fn accounts_in_order(&self) -> Vec<Account> {
        let mut all: Vec<Account> = self.all_accounts().cloned().collect();
        all.sort_by_key(|a| accounts::place(&a.id));
        all
    }

    fn account(&self, id: &str) -> Option<&Account> {
        self.all_accounts().find(|a| a.id == id)
    }

    /// The ids of the tiles.
    fn tiles(&self) -> Vec<String> {
        let ids = self.accounts_in_order().into_iter().map(|a| a.id);
        ids.chain([ADD.to_string()]).collect()
    }

    /// `None`: the first one.
    fn choose_tile(&mut self, id: Option<String>) {
        if id.as_deref() != self.chosen.id() || id.is_none() {
            (self.vendor, self.scroll) = (0, Scroll::default());
        }
        match id {
            Some(id) => self.chosen.select(id),
            None => self.chosen = Cursor::default(),
        }
    }

    /// Whom the keeper can be, without a model. One that is set is there, whatever became of it.
    fn whos(&self, set: Option<&Want>) -> Vec<Option<Want>> {
        let mut all = vec![None];
        for vendor in VENDORS {
            let its = self.view.accounts.iter().filter(|a| a.vendor == vendor);
            let ids: Vec<&str> = its.map(|a| a.id.as_str()).collect();
            let any = (!ids.is_empty()).then_some(vendor.as_str());
            let each = ids.iter().copied().filter(|_| ids.len() > 1);
            all.extend(any.into_iter().chain(each).map(Want::read));
        }
        let set = set.map(only_who);
        if !all.contains(&set) {
            all.push(set);
        }
        all
    }

    /// The models of the tool that is set. `None`: it has not answered, or not well.
    fn models_of(&self, want: &Want) -> Option<&Vec<Model>> {
        self.models.get(want.vendor.as_str())?.as_ref()
    }

    /// How hard this model can think; without a model, how hard any of its tool can.
    fn efforts(&self, want: &Want) -> Vec<String> {
        let mut all = Vec::new();
        for model in self.models_of(want).into_iter().flatten() {
            let is_it = want.model.as_ref().is_none_or(|name| *name == model.name);
            for effort in model.efforts.iter().filter(|_| is_it) {
                if !all.contains(effort) {
                    all.push(effort.clone());
                }
            }
        }
        all
    }

    /// The next entry of a row of the keeper, or the one before.
    fn turn_keeper(&self, row: KeeperRow, set: Option<Want>, by: isize) -> Option<Want> {
        if row == KeeperRow::Account {
            let who = turned(&self.whos(set.as_ref()), &set.as_ref().map(only_who), by)?;
            // The same tool has the same models.
            let same = set.filter(|set| set.vendor == who.vendor);
            let (model, effort) = same.map_or((None, None), |set| (set.model, set.effort));
            return Some(Want {
                model,
                effort,
                ..who
            });
        }
        let mut want = set?;
        // Without a list there is nothing to turn to, and what is set stays.
        if self.models_of(&want).is_none() {
            return Some(want);
        }
        if row == KeeperRow::Model {
            let names = self.models_of(&want).into_iter().flatten();
            let names = names.map(|m| m.name.clone()).collect();
            want.model = turned(&or_none(names, &want.model), &want.model, by);
            let efforts = self.efforts(&want);
            want.effort = want.effort.filter(|effort| efforts.contains(effort));
        } else {
            want.effort = turned(
                &or_none(self.efforts(&want), &want.effort),
                &want.effort,
                by,
            );
        }
        Some(want)
    }

    fn workers_at_work(&self) -> usize {
        let all = self.view.sessions.iter().filter(|s| s.role == Role::Worker);
        all.filter(|s| is_live(s) && self.view.running).count()
    }

    /// While the goal is stopped nobody would build it, nor before the work begins.
    fn can_ask_for_page(&self) -> bool {
        let v = &self.view;
        v.has_begun() && !v.has_page && !v.stopped && !v.is_finishing
    }

    /// Opens the chat with the words for it, behind what the owner has begun to write.
    fn ask_for_page(&mut self) {
        self.open(Tab::Chat);
        let begun = self.composer.text();
        if !begun.contains(WANTS_PAGE) {
            let gap = if begun.trim().is_empty() { "" } else { "\n" };
            self.paste(&format!("{gap}{WANTS_PAGE}"));
        }
    }

    /// Puts text into the field, or the image that it is the path of. Without text it is no text that
    /// was copied: some terminals say so in this way.
    pub fn paste(&mut self, text: &str) -> Option<Do> {
        if let Front::Naming(_, name, _) = &mut self.front {
            add_to_name(name, text);
            return None;
        }
        self.go_to_field();
        // The owner can be faster than the first look at the goal.
        let is_early = !self.has_view && self.front == Front::Nothing && !text.is_empty();
        if !self.is_field_in_front() && !is_early {
            return None;
        }
        if text.is_empty() {
            self.pastes += 1;
            return Some(Do::Paste);
        }
        self.put(text);
        None
    }

    /// Into the field, also while something else is in front of it.
    fn put(&mut self, text: &str) {
        match dropped(text) {
            None => self.insert(text),
            Some(Ok(image)) => self.add_image(image),
            Some(Err(e)) => {
                self.insert(text);
                let why = last_line(&e);
                self.say(format!("I took only the path of this image: {why}."), false);
            }
        }
    }

    /// What the owner has copied was read. It was meant for the field, whatever is in front by now.
    pub fn pasted(&mut self, copied: io::Result<Copied>) {
        self.pastes = self.pastes.saturating_sub(1);
        match copied {
            Ok(Copied::Image(image)) => {
                self.go_to_field();
                self.add_image(image);
            }
            Ok(Copied::Text(text)) => {
                self.go_to_field();
                self.put(&text);
            }
            Ok(Copied::Nothing) => self.say(
                "There is no image and no text on the clipboard of this computer.".to_string(),
                false,
            ),
            Err(e) => {
                let why = last_line(&e);
                self.say(format!("I could not paste what you copied: {why}."), false);
            }
        }
    }

    /// Its number is the next one of the goal. One that is in no text any more leaves its own free.
    fn add_image(&mut self, image: Image) {
        let before = |rewording: &Option<Rewording>| rewording.as_ref().map(|r| r.before.clone());
        let texts = [
            Some(self.composer.text().to_string()),
            Some(self.sent.clone()),
            before(&self.rewording),
            before(&self.sent_rewording),
            self.recalled.as_ref().map(|r| r.draft.clone()),
        ];
        let is_named = |n: u32| texts.iter().flatten().any(|t| named(t).any(|m| m == n));
        self.images.retain(|n, _| is_named(*n));
        let last = self.images.keys().next_back().copied().unwrap_or(0);
        let n = last.max(self.view.last_image) + 1;
        self.images.insert(n, image);
        self.insert(&images::name_of(n));
    }

    fn insert(&mut self, text: &str) {
        let lost = self.composer.insert(text);
        if lost > 0 {
            let words = format!(
                "The last {lost} characters did not fit. Put a long text in a file and name it \
                 here."
            );
            self.say(words, false);
        }
    }

    /// Typing always talks to the keeper, also where the field is not in sight.
    fn go_to_field(&mut self) {
        let is_read = matches!(
            self.front,
            Front::Workers
                | Front::History(_)
                | Front::Papers(..)
                | Front::Changes(..)
                | Front::Goal(_)
                | Front::Settings(_)
        );
        if is_read {
            self.open(Tab::Chat);
        }
    }

    /// What the owner has said, the newest first, and the goal at the end: the id of each, when it
    /// was, and the words. A draft has no goal yet beside what was said. Nobody goes back to before the
    /// last `/start` or `/goal`.
    fn prompts(&self) -> Vec<(&str, Option<DateTime<Utc>>, &str)> {
        let v = &self.view;
        let said = v.messages.iter().rev();
        let said = said.take_while(|m| m.at >= v.since);
        let said = said.filter(|m| m.who == Who::Owner);
        let said = said.map(|m| (m.id.as_str(), Some(m.at), m.text.as_str()));
        let goal = v.goal.as_deref().filter(|_| !v.is_draft);
        said.chain(goal.map(|goal| (GOAL, v.goal_at, goal)))
            .collect()
    }

    fn has_talk(&self) -> bool {
        matches!(self.screen(), Some(Screen::Talk | Screen::Work))
    }

    fn has_field(&self) -> bool {
        !matches!(self.screen(), None | Some(Screen::Accounts))
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Do> {
        let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if is_ctrl && key.code == KeyCode::Char('c') {
            return Some(Do::Leave);
        }
        self.mark = None;
        if let Front::Naming(of, name, before) = self.front.clone() {
            return self.name_key(key, of, name, before);
        }
        if self.names_key(key) {
            return None;
        }
        if is_ctrl && key.code == KeyCode::Char('v') {
            (self.note, self.note_ends, self.esc_at) = (None, None, None);
            return self.paste("");
        }
        if self.has_parts() && !matches!(self.front, Front::Asking(_)) {
            match key.code {
                KeyCode::Tab => self.turn_tab(1),
                KeyCode::BackTab => self.turn_tab(-1),
                KeyCode::Char(c) if c != ' ' && !is_ctrl => {
                    self.go_to_field();
                    return self.key_here(key);
                }
                _ => return self.key_here(key),
            }
            return None;
        }
        self.key_here(key)
    }

    fn key_here(&mut self, key: KeyEvent) -> Option<Do> {
        let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // One decision at a time, but the owner can go on writing.
        let is_enter = key.code == KeyCode::Enter && key.modifiers.is_empty();
        let is_esc = key.code == KeyCode::Esc;
        let since = self.esc_at.take();
        let looks_back = match self.front {
            Front::Back(_) | Front::Sure(..) => true,
            Front::Nothing => is_esc && self.has_talk(),
            Front::Workers
            | Front::History(_)
            | Front::Papers(..)
            | Front::Changes(..)
            | Front::Goal(_)
            | Front::Settings(_) => !is_enter,
            _ => false,
        };
        let is_switch =
            self.screen() == Some(Screen::Accounts) && matches!(key.code, KeyCode::Char(' ' | 'x'));
        let decides = is_enter
            || is_esc
            || is_switch
            || key.code == KeyCode::Tab
            || self.front != Front::Nothing;
        if self.busy.is_some() && decides && !looks_back {
            return None;
        }
        (self.note, self.note_ends) = (None, None);
        if self.front == Front::Nothing && is_esc && self.has_talk() {
            return self.esc(since);
        }
        if is_ctrl && key.code == KeyCode::Char('o') {
            self.shown = match (self.front.clone(), self.shown) {
                // The steps of a worker are always there.
                (Front::Workers, Shown::Talk) => Shown::Whole,
                (_, shown) => shown.next(),
            };
            self.keep_place();
            return None;
        }
        if is_ctrl && key.code == KeyCode::Char('g') && self.at_accounts.is_none() {
            self.open_goal();
            return None;
        }
        match self.front.clone() {
            Front::Workers => self.workers_key(key.code),
            Front::Settings(chosen) => self.settings_key(key.code, chosen),
            Front::Menu(chosen) => self.menu_key(key.code, chosen),
            Front::Asking(question) => self.question_key(key.code, question),
            // It has its keys before all others.
            Front::Naming(of, name, before) => self.name_key(key, of, name, before),
            Front::Keeper(row, want) => self.keeper_key(key.code, row, want),
            Front::Back(chosen) => self.back_key(key.code, chosen),
            Front::Sure(of, goes) => self.sure_key(key.code, of, goes),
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
            Front::Changes(_, _, before) | Front::Goal(before) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.front = *before;
                    self.scroll = Scroll::default();
                } else {
                    self.scroll_key(key.code);
                }
                None
            }
            Front::Nothing => self.screen_key(key),
        }
    }

    /// Esc on the talk: once it stops the keeper, twice it goes back.
    fn esc(&mut self, since: Option<DateTime<Utc>>) -> Option<Do> {
        if let Some(rewording) = self.rewording.take() {
            self.fill(&rewording.before);
            return None;
        }
        if since.is_some_and(|at| self.now - at < TWICE) && !self.prompts().is_empty() {
            self.front = Front::Back(None);
            return None;
        }
        self.esc_at = Some(self.now);
        if screens::keeper_at_work(&self.view).is_some() {
            self.stops_next = true;
            return self.waiting();
        }
        if self.busy.is_none() && !self.prompts().is_empty() {
            self.say("Esc once more to rewind.".to_string(), true);
            // As long as it is true.
            self.note_ends = Some(self.now + TWICE);
        }
        None
    }

    /// The list of what the owner said: the newest is at the bottom, and under it is now.
    fn back_key(&mut self, code: KeyCode, chosen: Option<String>) -> Option<Do> {
        let prompts = self.prompts();
        let chosen = chosen.as_deref();
        let at = prompts.iter().position(|(of, ..)| Some(*of) == chosen);
        let older = at.map_or(0, |at| at + 1);
        let older = older.min(prompts.len().saturating_sub(1));
        let newer = at.and_then(|at| at.checked_sub(1));
        let entry = |at: usize| prompts[at].0.to_string();
        let front = match (code, at) {
            (KeyCode::Up, _) if !prompts.is_empty() => Front::Back(Some(entry(older))),
            (KeyCode::Down, _) => Front::Back(newer.map(entry)),
            (KeyCode::Enter, Some(at)) => Front::Sure(entry(at), true),
            (KeyCode::Esc | KeyCode::Enter, _) => Front::Nothing,
            _ => return None,
        };
        self.front = front;
        None
    }

    /// Whether the owner goes back to before this one. Nothing is forgotten before they send it.
    fn sure_key(&mut self, code: KeyCode, of: String, goes: bool) -> Option<Do> {
        let goes = match code {
            KeyCode::Up | KeyCode::Down => {
                self.front = Front::Sure(of, code == KeyCode::Up);
                return None;
            }
            KeyCode::Enter => goes,
            KeyCode::Char('1') => true,
            KeyCode::Char('2') | KeyCode::Esc => false,
            _ => return None,
        };
        self.front = Front::Back(Some(of.clone()));
        if !goes {
            return None;
        }
        let prompts = self.prompts();
        let text = prompts.iter().find(|(id, ..)| *id == of).map(|p| p.2);
        let text = text?.to_string();
        self.front = Front::Nothing;
        self.tail = Tail::default();
        let before = self.composer.text().to_string();
        self.fill(&text);
        self.rewording = Some(Rewording { of, before });
        None
    }

    fn workers_key(&mut self, code: KeyCode) -> Option<Do> {
        let ids = self.follow_tasks();
        match code {
            KeyCode::Up => self.task.step(&ids, -1),
            KeyCode::Down => self.task.step(&ids, 1),
            KeyCode::Enter => {
                let of = self.left_by(self.task.id()?)?;
                return self.open_changes(of);
            }
            KeyCode::Esc => self.open(Tab::Chat),
            _ => {
                self.tail_key(code);
                return None;
            }
        }
        self.tail = Tail::default();
        None
    }

    fn settings_key(&mut self, code: KeyCode, chosen: Item) -> Option<Do> {
        let items = self.settings();
        let at = place_of(chosen, &items);
        match code {
            KeyCode::Up => self.front = Front::Settings(items[at.saturating_sub(1)]),
            KeyCode::Down => self.front = Front::Settings(items[(at + 1).min(items.len() - 1)]),
            KeyCode::Esc => self.open(Tab::Chat),
            // Nothing takes the place of a row that has just gone.
            KeyCode::Enter if items.contains(&chosen) => return self.choose(chosen),
            _ => {}
        }
        None
    }

    fn tail_key(&mut self, code: KeyCode) {
        let page = isize::from(self.seen.0.height.max(3) as i16 - 2);
        match code {
            KeyCode::Up => self.tail.by(1),
            KeyCode::Down => self.tail.by(-1),
            KeyCode::PageUp => self.tail.by(page),
            KeyCode::PageDown => self.tail.by(-page),
            KeyCode::End => self.tail.back = 0,
            _ => {}
        }
    }

    fn menu_key(&mut self, code: KeyCode, chosen: Item) -> Option<Do> {
        let items = self.menu_items();
        let at = place_of(chosen, &items);
        match code {
            KeyCode::Up => self.front = Front::Menu(items[at.saturating_sub(1)]),
            KeyCode::Down => self.front = Front::Menu(items[(at + 1).min(items.len() - 1)]),
            KeyCode::Esc | KeyCode::Tab => self.front = Front::Nothing,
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
            KeyCode::Esc => self.front = Front::Settings(Item::Instruments),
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
            // The chat says what came of it.
            Item::Stop | Item::Finish | Item::GoOn => {
                self.front = Front::Nothing;
                Some(match item {
                    Item::Stop => Do::Stop,
                    Item::Finish => Do::Finish,
                    _ => Do::GoOn,
                })
            }
            Item::Page => self.view.port.map(Do::OpenPage),
            Item::NoPage => {
                self.ask_for_page();
                None
            }
            Item::Result => {
                let (of, _) = screens::given(&self.view)?;
                self.open_changes(of)
            }
            Item::Instruments => {
                self.open_history();
                None
            }
            Item::Goal => {
                self.open_goal();
                None
            }
            Item::Notifications => Some(Do::Notify(self.view.is_quiet)),
            Item::Keeper => self.pick_keeper(false),
            Item::SomethingNew => {
                self.front = Front::Nothing;
                Some(Do::End)
            }
            Item::Leave | Item::LeaveAtWork => Some(Do::Leave),
        }
    }

    fn screen_key(&mut self, key: KeyEvent) -> Option<Do> {
        match (self.screen(), key.code) {
            (_, KeyCode::Esc) if self.way_back().0 == "esc" => self.at_accounts = None,
            (_, KeyCode::Esc) => {}
            (_, KeyCode::Tab) => self.front = Front::Menu(Item::Back),
            // The owner types at once, and the goal is still being read.
            (None, _) => {
                self.composer.key(key);
            }
            (Some(Screen::Accounts), code) => return self.accounts_key(code),
            (Some(screen), KeyCode::Enter) if key.modifiers.is_empty() => {
                return self.enter(screen);
            }
            (_, KeyCode::End) if self.tail.back > 0 => self.tail.back = 0,
            _ if self.composer.key(key) => {}
            (_, code @ (KeyCode::Up | KeyCode::Down)) => {
                let is_up = code == KeyCode::Up;
                if !self.composer.step_line(self.box_width, !is_up) {
                    self.recall(is_up);
                }
                // Nobody is typing that name now, and the next key goes on from here.
                self.names.close(self.composer.at_word());
            }
            (_, code) => self.tail_key(code),
        }
        None
    }

    /// Puts what the owner said before into the field, or after it, and at the end what they were
    /// writing. What they changed in it is something they are writing.
    fn recall(&mut self, is_older: bool) {
        let v = &self.view;
        // Also what nobody can go back to any more: here it is only copied.
        let words = v.messages.iter().rev().filter(|m| m.who == Who::Owner);
        let goal = v.goal.as_ref().filter(|_| v.has_begun() || v.is_again());
        let before = v.turns.iter().rev().filter_map(|turn| match &turn.to {
            TurnTo::Talk { goal, .. } => Some(goal),
            TurnTo::Work => None,
        });
        let mut said: Vec<String> = Vec::new();
        for text in words.map(|m| &m.text).chain(goal).chain(before) {
            // As the field holds it.
            let text = Composer::with(text).text().to_string();
            if !text.is_empty() && said.last() != Some(&text) {
                said.push(text);
            }
        }
        let now = self.composer.text();
        let recalled = self.recalled.take().filter(|r| r.text == now);
        let (newer, draft) = match recalled {
            Some(r) if is_older => (Some(r.newer + 1), r.draft),
            Some(r) => (r.newer.checked_sub(1), r.draft),
            None if is_older => (Some(0), now.to_string()),
            None => return,
        };
        let Some(newer) = newer else {
            self.composer = Composer::with(&draft);
            return;
        };
        // The first one stays.
        let newer = newer.min(said.len().saturating_sub(1));
        let Some(text) = said.get(newer).cloned() else {
            return;
        };
        self.composer = Composer::with(&text);
        self.recalled = Some(Recalled { newer, text, draft });
    }

    fn enter(&mut self, screen: Screen) -> Option<Do> {
        // What is typed stays in the field.
        if self.has_no_keeper() {
            return self.pick_keeper(true);
        }
        // What was copied belongs to these words, and is there in a moment.
        if self.pastes > 0 {
            return None;
        }
        let typed = self.composer.text().trim().to_string();
        let is_new = screen == Screen::Start;
        let command = self.command();
        let has_begun = self.view.has_begun();
        let (word, other) = self.commands();
        match &command {
            Some(_) if self.rewording.is_some() => {
                let why = if has_begun {
                    ""
                } else {
                    ": the goal goes back too"
                };
                let words = format!("First send this without {word}, or cancel it{why}.");
                self.say(words, false);
                return None;
            }
            // It is written out first: only the whole word begins anything.
            Some(Command::Part) => {
                let gap = if self.view.is_draft { "" } else { " " };
                self.composer = Composer::with(&format!("{word}{gap}"));
                return None;
            }
            Some(Command::Whole(words)) if is_new && words.is_empty() => {
                let words = "Write what you want behind it. Or say it without, and we talk first.";
                self.say(words.to_string(), false);
                return None;
            }
            _ => {}
        }
        // It has nothing to do now. What stands behind it can be sent without it.
        if let Some(words) = behind(other, &typed) {
            self.fill(&words);
            let why = match screen {
                _ if has_begun => "The work has already begun.",
                Screen::Start => "Enter sends what you write: we work out the goal together.",
                _ => "We are already working out the goal.",
            };
            self.say(why.to_string(), true);
            return None;
        }
        if !typed.is_empty() {
            self.composer = Composer::default();
            self.tail = Tail::default();
            self.sent = typed.clone();
            self.sent_rewording = self.rewording.take();
            let instead_of = self.sent_rewording.as_ref().map(|r| r.of.clone());
            return match (command, instead_of) {
                (Some(Command::Whole(words)), _) if is_new => Some(Do::Start(words)),
                (Some(Command::Whole(words)), _) => {
                    let words = Some(words).filter(|words| !words.is_empty());
                    if has_begun {
                        return Some(Do::Goal(words));
                    }
                    self.begins(words)
                }
                _ if is_new => Some(Do::Talk(typed)),
                (_, Some(of)) => Some(Do::SayInstead(of, typed)),
                _ => Some(Do::Say(typed)),
            };
        }
        let does = self.offered()?;
        let (shown, since) = &self.in_sight;
        if shown.as_ref() != Some(&does) || self.now - *since < IN_SIGHT {
            return None;
        }
        Some(does)
    }

    /// Begins the work on a draft with the goal that the owner sees now. Without one it is the words with
    /// which the talk began, or the goal that was in force.
    fn begins(&self, text: Option<String>) -> Option<Do> {
        let goal = self.goal_text().or(self.view.goal.as_deref())?.to_string();
        Some(Do::Begin { goal, text })
    }

    fn accounts_key(&mut self, code: KeyCode) -> Option<Do> {
        self.chosen.follow(&self.tiles());
        let id = self.chosen.id().unwrap_or_default().to_string();
        let Some(account) = self.account(&id).cloned() else {
            return self.vendor_key(code);
        };
        // Of one that is on its way out nothing else can be changed.
        let is_leaving = account.removal.is_some() || self.removing.contains_key(&id);
        match code {
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right => self.step_tile(code),
            KeyCode::Char('a') => self.choose_tile(Some(ADD.to_string())),
            KeyCode::Char('x') if account.already_here => {
                let name = name_of(&account);
                let words =
                    format!("{name} is signed in without hx. It can be turned off, not removed.");
                self.say(words, false);
            }
            KeyCode::Char('x') if self.removing.contains_key(&id) => {}
            KeyCode::Char('x') if is_leaving => return Some(Do::Remove(id)),
            KeyCode::Char('x') => self.ask(Asks::Remove, id),
            KeyCode::Char('r') if !is_leaving => {
                let name = account.name.unwrap_or_default();
                self.front = Front::Naming(id, name.clone(), name);
            }
            KeyCode::Char(' ') if !is_leaving => {
                if account.selected && who_with(&self.view, &id).is_some() {
                    self.ask(Asks::TurnOff, id);
                    return None;
                }
                return Some(Do::Select {
                    account: id,
                    is_on: !account.selected,
                    stop: false,
                });
            }
            KeyCode::Enter if !is_leaving && !account.signed_in => {
                return Some(Do::SignIn {
                    vendor: account.vendor,
                    account: Some(id),
                });
            }
            // On to the goal. Once there is one, the other parts are always at hand.
            KeyCode::Enter if self.has_parts() => {}
            KeyCode::Enter if self.can_go_on() => self.at_accounts = None,
            KeyCode::Enter => {
                let words = "Turn on an account that is signed in first, with the space bar.";
                self.say(words.to_string(), false);
            }
            KeyCode::PageUp => self.scroll.by(-1),
            KeyCode::PageDown => self.scroll.by(1),
            _ => self.scroll_key(code),
        }
        None
    }

    /// The free tile: which vendor, and its sign-in.
    fn vendor_key(&mut self, code: KeyCode) -> Option<Do> {
        let is_alone = self.tiles().len() == 1;
        match code {
            KeyCode::Up | KeyCode::Left if self.vendor > 0 && (is_alone || code == KeyCode::Up) => {
                self.vendor -= 1;
            }
            KeyCode::Down | KeyCode::Right if is_alone || code == KeyCode::Down => {
                self.vendor = (self.vendor + 1).min(VENDORS.len() - 1);
            }
            KeyCode::Up | KeyCode::Left => self.step_tile(code),
            KeyCode::Enter => {
                return Some(Do::SignIn {
                    vendor: VENDORS[self.vendor],
                    account: None,
                });
            }
            _ => self.scroll_key(code),
        }
        None
    }

    /// To the tile that stands there. In the last row, which may be shorter, it is the nearest one.
    fn step_tile(&mut self, code: KeyCode) {
        let ids = self.tiles();
        self.chosen.follow(&ids);
        let (at, last, across) = (self.chosen.index(), ids.len() - 1, self.across);
        let to = match code {
            KeyCode::Left => at.saturating_sub(1),
            KeyCode::Right => at + 1,
            KeyCode::Up => at.checked_sub(across).unwrap_or(at),
            _ if at / across < last / across => at + across,
            _ => at,
        };
        self.choose_tile(ids.get(to.min(last)).cloned());
    }

    fn ask(&mut self, asks: Asks, of: String) {
        self.front = Front::Asking(Question { asks, of, at: 0 });
    }

    /// While a name is typed every key is for it.
    fn name_key(
        &mut self,
        key: KeyEvent,
        of: String,
        mut name: String,
        before: String,
    ) -> Option<Do> {
        let [is_ctrl, is_alt] =
            [KeyModifiers::CONTROL, KeyModifiers::ALT].map(|m| key.modifiers.contains(m));
        (self.note, self.note_ends) = (None, None);
        self.front = Front::Nothing;
        match key.code {
            KeyCode::Esc => return None,
            KeyCode::Enter => {
                let name = name.trim_end().to_string();
                // Not that of the record: the one of before can have come back meanwhile.
                return (name != before).then_some(Do::Rename { account: of, name });
            }
            KeyCode::Backspace => _ = name.pop(),
            // Some terminals say AltGr as both.
            KeyCode::Char(c) if is_ctrl == is_alt => {
                add_to_name(&mut name, c.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
        self.front = Front::Naming(of, name, before);
        None
    }

    /// The key that leaves the accounts, and what it does.
    fn way_back(&self) -> (&'static str, &'static str) {
        let has_place = self.at_accounts == Some(By::Owner) || self.has_parts();
        let can_go_back = has_place && screen_of(&self.view) != Screen::Accounts;
        match can_go_back {
            true => ("esc", "back"),
            false => ("tab", "menu"),
        }
    }

    /// An account that can be used is on.
    fn can_go_on(&self) -> bool {
        self.view.accounts.iter().any(|a| a.signed_in)
    }

    fn question_key(&mut self, code: KeyCode, question: Question) -> Option<Do> {
        let Question { asks, of, at } = question;
        let last = asks.answers() - 1;
        let at = match code {
            KeyCode::Up | KeyCode::Left => at.saturating_sub(1),
            KeyCode::Down | KeyCode::Right => (at + 1).min(last),
            KeyCode::Esc => {
                self.front = Front::Nothing;
                return None;
            }
            KeyCode::Enter => {
                self.front = Front::Nothing;
                return match (asks, at) {
                    (Asks::Remove, 1) => Some(Do::Remove(of)),
                    (Asks::TurnOff, 0 | 1) => Some(Do::Select {
                        account: of,
                        is_on: false,
                        stop: at == 1,
                    }),
                    _ => None,
                };
            }
            _ => return None,
        };
        self.front = Front::Asking(Question { asks, of, at });
        None
    }

    fn keeper_key(&mut self, code: KeyCode, row: KeeperRow, want: Option<Want>) -> Option<Do> {
        let at = row as usize;
        let back = match self.has_parts() && !self.picks_from_chat {
            true => Front::Settings(Item::Keeper),
            false => Front::Nothing,
        };
        self.front = match code {
            KeyCode::Up => Front::Keeper(KEEPER_ROWS[at.saturating_sub(1)], want),
            KeyCode::Down => Front::Keeper(KEEPER_ROWS[(at + 1).min(2)], want),
            KeyCode::Left => Front::Keeper(row, self.turn_keeper(row, want, -1)),
            KeyCode::Right => Front::Keeper(row, self.turn_keeper(row, want, 1)),
            KeyCode::Esc => back,
            KeyCode::Enter => {
                self.front = back;
                return Some(Do::Keeper(want.map(|want| want.words())));
            }
            _ => return None,
        };
        None
    }

    fn scroll_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.scroll.by(-1),
            KeyCode::Down => self.scroll.by(1),
            KeyCode::PageUp => self.scroll.by(-10),
            KeyCode::PageDown => self.scroll.by(10),
            KeyCode::Home => self.scroll.at = 0,
            KeyCode::End => self.scroll.at = self.scroll.max,
            _ => {}
        }
    }
}

/// Adds what is typed or pasted to a name, as much as fits: one line, and one space at a time.
fn add_to_name(name: &mut String, more: &str) {
    let space = |c: char| if c.is_whitespace() { ' ' } else { c };
    let more: String = more.chars().map(space).collect();
    for c in clean(&more).chars() {
        if c == ' ' && (name.is_empty() || name.ends_with(' ')) {
            continue;
        }
        name.push(c);
        if width(name) > NAME_WIDE {
            name.pop();
            break;
        }
    }
}

/// The vendor or the account of a keeper, without its model and effort.
fn only_who(want: &Want) -> Want {
    Want {
        model: None,
        effort: None,
        ..want.clone()
    }
}

/// None first, then all of them, and the one that is set, also when it is no longer among them.
fn or_none(all: Vec<String>, set: &Option<String>) -> Vec<Option<String>> {
    let mut all: Vec<_> = [None]
        .into_iter()
        .chain(all.into_iter().map(Some))
        .collect();
    if !all.contains(set) {
        all.push(set.clone());
    }
    all
}

/// The entry `by` places from the one that is set. After the last one comes the first.
fn turned<T: PartialEq + Clone>(all: &[Option<T>], set: &Option<T>, by: isize) -> Option<T> {
    let at = all.iter().position(|one| one == set).unwrap_or(0) as isize;
    all[(at + by).rem_euclid(all.len() as isize) as usize].clone()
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
    /// The files of the project.
    Files(Vec<String>),
    /// The sign-ins of this computer are found, with the records as they are then.
    Looked(io::Result<View>),
    Models(ProviderKind, Option<Vec<Model>>),
    /// What the tool of an account said about it. What is used of it is on record then.
    Address(Account, Option<String>),
    /// How a decision went, with the records as they are after it.
    Did(Result<Outcome, String>, io::Result<View>),
    /// The same for an account that was to be removed.
    Removed(String, Result<(), String>, io::Result<View>),
    /// No program here took these words for the owner to paste.
    NotCopied(String),
    Changes(Between, Result<Changes, String>),
    /// What the owner has copied somewhere.
    Pasted(io::Result<Copied>),
    /// Nothing here could open the page at this port.
    NoBrowser(u16),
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
pub fn run_window(w: Window) -> io::Result<()> {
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
    app.show_looking(true);
    look_here(&w, &tell);
    let mut guard = Guard::enter()?;
    if tells_keys_apart() {
        app.new_line = "shift+enter";
    }
    let mut outside = Outside {
        w,
        tell,
        look,
        news,
        started: None,
    };
    let mut focus = Focus::default();
    while !ending.asked.load(Ordering::Relaxed) {
        outside.hear(&mut app);
        app.now = Utc::now();
        outside.ask_accounts(&mut app);
        if app.wants_start() {
            find_start(&outside.w, &outside.tell);
        }
        if app.wants_files() {
            find_files(&outside.w, &outside.tell);
        }
        if let Some(act) = app.waiting() {
            outside.start(&mut app, act);
        }
        app.look();
        focus.show(app.view.home.as_deref());
        guard.screen.draw(|f| app.draw(f))?;
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let mut event = event::read()?;
        // Each small movement of the mouse is an event, and says nothing.
        let is_moved = |e: &Event| matches!(e, Event::Mouse(m) if m.kind == MouseEventKind::Moved);
        while is_moved(&event) && event::poll(Duration::ZERO)? {
            event = event::read()?;
        }
        focus.hear(&event);
        let act = match event {
            Event::Key(key) if key.modifiers.contains(KeyModifiers::CONTROL) => match key.code {
                KeyCode::Char('z') => {
                    guard.suspend()?;
                    focus.is_here = false;
                    None
                }
                KeyCode::Char('l') => {
                    guard.screen.clear()?;
                    None
                }
                _ => app.key(key),
            },
            Event::Key(key) => app.key(key),
            Event::Mouse(mouse) => app.mouse(mouse),
            Event::Paste(text) => app.paste(&text),
            _ => None,
        };
        match act {
            None => {}
            Some(Do::Leave) => return Ok(()),
            Some(Do::SignIn { vendor, account }) => {
                let done = sign_in(&mut guard, &outside.w.root, vendor, account.as_deref())?;
                // The owner was away for a while, and what they typed was for the tool.
                app.now = Utc::now();
                focus.is_here = false;
                while event::poll(Duration::ZERO)? {
                    focus.hear(&event::read()?);
                }
                match done {
                    Ok(account) => app.connected(&account),
                    Err(words) => app.say(words, false),
                }
                let _ = outside.look.send(());
            }
            Some(Do::Copy(words)) => {
                let tell = outside.tell.clone();
                std::thread::spawn(move || {
                    if !desktop::copy(&words) {
                        let _ = tell.send(News::NotCopied(words));
                    }
                });
            }
            Some(Do::Paste) => {
                let tell = outside.tell.clone();
                std::thread::spawn(move || {
                    let _ = tell.send(News::Pasted(desktop::copied()));
                });
            }
            // Beside what is on its way: it changes nothing here.
            Some(Do::OpenPage(port)) => {
                let tell = outside.tell.clone();
                std::thread::spawn(move || {
                    if !desktop::open(&address(port)) {
                        let _ = tell.send(News::NoBrowser(port));
                    }
                });
            }
            // The same: a large change takes a while, and the owner can write on.
            Some(Do::ReadChanges(of)) => {
                let (tell, home) = (outside.tell.clone(), app.view.home.clone());
                std::thread::spawn(move || {
                    let versions = Versions::open(&home.unwrap_or_default());
                    let read = versions.changes(&of.since, &of.version);
                    let read = read.map_err(|e| format!("I could not read it: {}.", last_line(&e)));
                    let _ = tell.send(News::Changes(of, read));
                });
            }
            Some(Do::AskModels) => outside.ask_models(&mut app),
            // It is one small file: the next key finds it done.
            Some(Do::Select {
                account,
                is_on,
                stop,
            }) => match accounts::select(&outside.w.root, &account, is_on, stop) {
                Ok(()) => app.turn(&account, is_on),
                Err(e) => app.say(whole_line(&e), false),
            },
            Some(Do::Rename { account, name }) => {
                match accounts::rename(&outside.w.root, &account, &name) {
                    Ok(()) => app.renamed(&account, name),
                    Err(e) => app.say(whole_line(&e), false),
                }
            }
            Some(Do::Notify(on)) => match notices::turn(&outside.w.root, on) {
                Ok(()) => app.turn_notifications(on),
                Err(e) => app.say(whole_line(&plain(e)), false),
            },
            Some(act) => outside.start(&mut app, act),
        }
    }
    Ok(())
}

/// Whether the owner looks at this window, as far as its terminal says it. The engine is shown it, and
/// calls them only when they do not. While another program has the terminal nothing is known.
#[derive(Default)]
struct Focus {
    is_here: bool,
    /// The goal that has the sign, and since when.
    shown: Option<(PathBuf, Instant)>,
}

impl Focus {
    fn hear(&mut self, event: &Event) {
        match event {
            Event::FocusGained => self.is_here = true,
            Event::FocusLost => self.is_here = false,
            _ => {}
        }
    }

    fn show(&mut self, home: Option<&Path>) {
        let home = home.filter(|_| self.is_here);
        if let Some((of, at)) = &self.shown {
            if home != Some(of) {
                end_look(of);
            } else if at.elapsed() < notices::RENEWED {
                return;
            }
        }
        self.shown = home.map(|home| {
            note_look(home);
            (home.to_path_buf(), Instant::now())
        });
    }
}

impl Drop for Focus {
    fn drop(&mut self) {
        self.show(None);
    }
}

type Kept<'a> = (
    &'a mut BTreeMap<String, Vec<Line<'static>>>,
    &'a mut (usize, bool),
);

/// The entries as lines, and where each begins. The lines of what is over are kept: a talk can be
/// long.
fn lines_of(
    entries: &[chat::Entry],
    view: &View,
    width: usize,
    is_whole: bool,
    (kept, kept_for): Kept,
) -> (Vec<Line<'static>>, Vec<Start>) {
    if *kept_for != (width, is_whole) {
        kept.clear();
        *kept_for = (width, is_whole);
    }
    let page = chat::Page {
        // Narrower than this nothing can be read anyway.
        width: width.max(20),
        is_whole,
        view,
    };
    let (mut lines, mut starts) = (Vec::new(), Vec::new());
    let mut was_short = false;
    for entry in entries {
        let now;
        let its = if entry.is_now {
            now = page.lines(entry);
            &now
        } else {
            let its = kept.entry(entry.key());
            its.or_insert_with(|| page.lines(entry))
        };
        // Each begins with a line of air.
        let skip = usize::from(was_short && entry.is_short());
        starts.push(Start {
            id: entry.id.clone(),
            line: lines.len(),
            is_cut: its.iter().any(chat::is_cut) || !entry.holds().is_empty(),
            holds: entry.holds(),
        });
        lines.extend_from_slice(&its[skip..]);
        was_short = entry.is_short();
    }
    (lines, starts)
}

/// The part of a line between two columns.
fn between(line: &str, from: usize, to: usize) -> String {
    let mut x = 0;
    let mut words = String::new();
    for c in line.chars() {
        if (from..to).contains(&x) {
            words.push(c);
        }
        x += crate::text::width(c.encode_utf8(&mut [0; 4]));
    }
    words.trim_end().to_string()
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
                News::Files(files) => app.show_files(files),
                News::Looked(view) => {
                    app.show_looking(false);
                    self.take_in(app, view);
                }
                News::Models(vendor, models) => app.show_models(vendor, models),
                News::Address(of, address) => {
                    let now = app.account(&of.id);
                    // Else another one has its number by now.
                    if now.is_some_and(|a| a.signed_in_at == of.signed_in_at) {
                        app.show_address(&of.id, address);
                    }
                }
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
                News::Removed(id, outcome, view) => {
                    app.removed(&id, outcome.err());
                    self.take_in(app, view);
                }
                // The terminal may be on another computer, and that is where the owner pastes.
                News::NotCopied(words) => {
                    let _ = copy_by_terminal(&words);
                    let said = "I asked your terminal to copy it. If it did not, mark it with \
                                Shift held.";
                    app.say(said.to_string(), true);
                }
                News::Changes(of, read) => app.show_changes(&of, read),
                News::Pasted(copied) => app.pasted(copied),
                News::NoBrowser(port) => {
                    let page = address(port);
                    app.say(format!("No browser opens here. It is at {page}."), false);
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

    /// Asks each tool that the keeper can be once, on a thread of its own.
    fn ask_models(&self, app: &mut App) {
        for vendor in VENDORS {
            let is_its = |a: &&Account| a.vendor == vendor && a.signed_in;
            let Some(account) = app.view.accounts.iter().find(is_its).cloned() else {
                // Nobody can be asked.
                app.models.entry(vendor.as_str()).or_default();
                continue;
            };
            if app.models.get(vendor.as_str()).is_some_and(Option::is_some) {
                continue;
            }
            let (root, tell) = (self.w.root.clone(), self.tell.clone());
            std::thread::spawn(move || {
                let models = accounts::models(&root, &account).ok();
                let _ = tell.send(News::Models(vendor, models));
            });
        }
    }

    /// Asks the tools of the accounts in sight whose they are and how much of them is left.
    fn ask_accounts(&self, app: &mut App) {
        for account in app.to_ask() {
            let (root, tell) = (self.w.root.clone(), self.tell.clone());
            let look = self.look.clone();
            let is_new = app.is_new.contains(&account.id);
            std::thread::spawn(move || {
                std::thread::scope(|both| {
                    // Without an answer the last reading stays.
                    let _ = both.spawn(|| accounts::read_limits(&root, &account).is_ok());
                    let whose = accounts::whose(&root, &account).ok().flatten();
                    // Without it the name is not remembered, and that is all.
                    let _ = whose
                        .as_ref()
                        .map(|whose| accounts::remember_name(&root, &account, whose, is_new));
                    let address = whose.map(|whose| whose.address);
                    let _ = tell.send(News::Address(account.clone(), address));
                });
                let _ = look.send(());
            });
        }
    }

    /// Carries out a decision on a thread of its own.
    fn start(&mut self, app: &mut App, act: Do) {
        app.begin(&act);
        let (tell, view) = (self.tell.clone(), app.view.clone());
        let images = app.images.clone();
        let (root, project) = (self.w.root.clone(), self.w.project.clone());
        std::thread::spawn(move || {
            if let Do::Remove(id) = act {
                let outcome = remove(&root, &id, &view.name_of(&id));
                let _ = tell.send(News::Removed(id, outcome, data::read(&root, &project)));
                return;
            }
            let outcome = carry_out(&root, &project, &view, &images, act);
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

/// Looks for the sign-ins that the tools have on this computer.
fn look_here(w: &Window, tell: &Sender<News>) {
    let (root, project, tell) = (w.root.clone(), w.project.clone(), tell.clone());
    std::thread::spawn(move || {
        // Without them the owner still can sign in.
        let _ = find_present(&root);
        let _ = tell.send(News::Looked(data::read(&root, &project)));
    });
}

fn find_start(w: &Window, tell: &Sender<News>) {
    let (project, tell) = (w.project.clone(), tell.clone());
    std::thread::spawn(move || {
        let _ = tell.send(News::Start(data::start_line(&project)));
    });
}

fn find_files(w: &Window, tell: &Sender<News>) {
    let (project, tell) = (w.project.clone(), tell.clone());
    std::thread::spawn(move || {
        let _ = tell.send(News::Files(data::files_of(&project, data::MOST_FILES)));
    });
}

/// Lends the terminal to the vendor's own sign-in. The inner result is what to tell the owner.
fn sign_in(
    guard: &mut Guard,
    root: &Path,
    vendor: ProviderKind,
    account: Option<&str>,
) -> io::Result<Result<Account, String>> {
    let mut connecting = match connect(root, vendor, account) {
        Ok(connecting) => connecting,
        Err(e) => return Ok(Err(whole_line(&e))),
    };
    let done = guard.lend(|| {
        println!(
            "The sign-in of {} opens now. hx does not see your password.{}\n",
            shown(vendor),
            match cfg!(target_os = "macos") {
                true => " If a window about a keychain appears, press Cancel.",
                false => "",
            }
        );
        // Whether it worked is asked of the tool, not read from how the login ended.
        let _ = connecting.login.status();
        connecting.finish()
    })?;
    Ok(done.map_err(|e| whole_line(&e)))
}

fn remove(root: &Path, id: &str, name: &str) -> Result<(), String> {
    accounts::remove(root, id, || is_at_work(root, id)).map_err(|e| {
        let why = last_line(&e);
        format!("{name} is not removed yet: {why}. It is not used any more. Press x to try again.")
    })
}

fn carry_out(
    root: &Path,
    project: &Path,
    view: &View,
    images: &Images,
    act: Do,
) -> Result<Outcome, String> {
    let opened = match &act {
        Do::Talk(words) => Some((words, Opened::Draft, "begin")),
        Do::Start(words) => Some((words, Opened::Started, "copy the project")),
        _ => None,
    };
    if let Some((words, opened, what)) = opened {
        let made = open_goal(root, project, words, images, opened);
        return made.map(|_| Outcome::Seen).map_err(|e| {
            let why = last_line(&plain(e));
            format!("I could not {what}: {why}. Nothing was changed.")
        });
    }
    if let Do::Keeper(who) = act {
        let done = choose_keeper(
            root,
            &KeeperChoice {
                who,
                at: Utc::now(),
            },
        );
        return done.map(|()| Outcome::Seen).map_err(|e| whole_line(&e));
    }
    let home = view.home.as_deref().ok_or(NO_ANSWER)?;
    let decide = |decision| OwnerCommand::Decide { decision };
    match act {
        Do::Say(text) => say(home, text, None, images),
        Do::SayInstead(of, text) => say(home, text, Some(of), images),
        Do::Begin { goal, text } => {
            let begin = |text: String| OwnerDecision::Start {
                goal,
                text: Some(text).filter(|text| !text.is_empty()),
            };
            decided(home, text.unwrap_or_default(), images, begin).map(|()| Outcome::Seen)
        }
        Do::Goal(text) => {
            let open = |text: String| OwnerDecision::Goal {
                text: Some(text).filter(|text| !text.is_empty()),
            };
            decided(home, text.unwrap_or_default(), images, open).map(|()| Outcome::Seen)
        }
        Do::Interrupt => send(home, OwnerCommand::Interrupt).map(|()| Outcome::Seen),
        Do::Stop => send(home, OwnerCommand::Stop).map(|()| Outcome::Seen),
        Do::Finish => send(home, OwnerCommand::Finish).map(|()| Outcome::Seen),
        Do::GoOn => {
            send(home, OwnerCommand::Resume)?;
            Ok(Outcome::Seen)
        }
        Do::Read(id) => {
            let words = data::papers(home, &view.instruments, &id);
            words.map(Outcome::Papers).map_err(|e| whole_line(&e))
        }
        Do::End => {
            send(home, decide(OwnerDecision::End))?;
            Ok(Outcome::Seen)
        }
        Do::Leave
        | Do::SignIn { .. }
        | Do::Select { .. }
        | Do::Rename { .. }
        | Do::Remove(_)
        | Do::AskModels
        | Do::Copy(_)
        | Do::Paste
        | Do::OpenPage(_)
        | Do::Notify(_)
        | Do::ReadChanges(_)
        | Do::Keeper(_)
        | Do::Talk(_)
        | Do::Start(_) => Ok(Outcome::Seen),
    }
}

fn say(
    home: &Path,
    text: String,
    instead_of: Option<String>,
    images: &Images,
) -> Result<Outcome, String> {
    let say = |text| OwnerDecision::Say { text, instead_of };
    decided(home, text, images, say).map(|()| Outcome::Sent)
}

/// Sends a decision with words in it. The images first: who reads the words finds them.
fn decided(
    home: &Path,
    text: String,
    images: &Images,
    decision: impl FnOnce(String) -> OwnerDecision,
) -> Result<(), String> {
    let (text, made) = keep(home, &text, images).map_err(|e| {
        let why = last_line(&plain(e));
        format!("I could not keep the image: {why}. Nothing was sent.")
    })?;
    let decision = decision(text);
    let sent = send(home, OwnerCommand::Decide { decision });
    // Where the words may have arrived after all, they stay.
    if sent.as_ref().is_err_and(|why| why != NOT_KNOWN) {
        forget(&made);
    }
    sent
}

fn send(home: &Path, command: OwnerCommand) -> Result<(), String> {
    match send_owner_command(home, command, ANSWER) {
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
    use hx_core::{record_charter, start_charter, Ledger};

    use super::*;

    #[test]
    fn an_error_fits_into_a_sentence() {
        assert_eq!(
            last_line(&"fatal: no\nThe disk is full.\n\n"),
            "The disk is full"
        );
        assert_eq!(last_line(&""), "");
    }

    #[test]
    fn the_goal_has_the_sign_only_while_its_window_has_the_focus() {
        let [one, two] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let has = |home: &tempfile::TempDir| home.path().join("looked-at").exists();
        let mut focus = Focus::default();
        focus.show(Some(one.path()));
        assert!(!has(&one), "a terminal that says nothing");
        focus.hear(&Event::FocusGained);
        focus.show(Some(one.path()));
        assert!(has(&one));
        focus.hear(&Event::FocusLost);
        focus.show(Some(one.path()));
        assert!(!has(&one));
        focus.hear(&Event::FocusGained);
        focus.show(Some(one.path()));
        focus.show(Some(two.path()));
        assert!(!has(&one) && has(&two), "the next goal");
        drop(focus);
        assert!(!has(&two), "the window has closed");
    }

    /// Also without a supervisor: then the window writes under its lock.
    #[test]
    fn stop_and_go_on_reach_the_goal() {
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::open(dir.path()).unwrap();
        record_charter(&mut ledger, GOAL, "x").unwrap();
        start_charter(&mut ledger, GOAL, None).unwrap();
        drop(ledger);
        let view = View {
            home: Some(dir.path().to_path_buf()),
            ..View::default()
        };
        let stop = dir.path().join("STOP");
        for (act, is_stopped) in [(Do::Stop, true), (Do::GoOn, false)] {
            let done = carry_out(dir.path(), dir.path(), &view, &Images::new(), act);
            assert_eq!(done, Ok(Outcome::Seen));
            assert_eq!(stop.exists(), is_stopped);
        }
    }

    #[test]
    fn an_image_is_kept_with_the_words_that_arrive_and_with_no_others() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mut ledger = Ledger::open(home).unwrap();
        record_charter(&mut ledger, GOAL, "x").unwrap();
        start_charter(&mut ledger, GOAL, None).unwrap();
        drop(ledger);
        let view = View {
            home: Some(home.to_path_buf()),
            ..View::default()
        };
        let image = |bytes: &[u8]| Image {
            kind: "png".to_string(),
            bytes: Arc::new(bytes.to_vec()),
        };
        let images = Images::from([(1, image(b"one")), (2, image(b"two"))]);
        let does = |act| carry_out(home, home, &view, &images, act);
        let kept = || std::fs::read_dir(home.join("images")).unwrap().count();
        let like = "Like [image 2]".to_string();
        assert!(does(Do::SayInstead("n7".to_string(), like.clone())).is_err());
        assert_eq!(kept(), 0);
        assert_eq!(does(Do::Say(like)), Ok(Outcome::Sent));
        assert_eq!(std::fs::read(home.join("images/2.png")).unwrap(), b"two");
        let instead = Do::SayInstead(GOAL.to_string(), "Make [image 1]".to_string());
        assert_eq!(does(instead), Ok(Outcome::Sent));
        let ledger = Ledger::open(home).unwrap();
        let goal = hx_core::keeper::talk(&ledger).unwrap().goal;
        assert_eq!((goal.as_str(), kept()), ("Make [image 1]", 2));
    }
}
