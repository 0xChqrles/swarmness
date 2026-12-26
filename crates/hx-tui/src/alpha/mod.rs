//! The window of `hx`: one goal in one project, one thing on the screen at a time.
//!
//! [`data`] reads, [`screens`] says which screen is shown and draws it. Here is what keys do, and
//! the loop. Whatever may take a while runs on a thread of its own, so the window always answers.

pub mod data;
pub mod screens;

use std::collections::BTreeMap;
use std::io;
use std::mem::take;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use hx_adapters::accounts::{
    self, choose_keeper, connect, find_present, shown, Account, KeeperChoice, Model, Want, VENDORS,
};
use hx_adapters::ProviderKind;
use hx_bench::common::{plain, BenchError};
use hx_bench::goal::start_goal;
use hx_bench::owner_decisions::OwnerDecision;
use hx_bench::services::address;
use hx_bench::supervisor::{send_owner_command, OwnerCommand};
use hx_core::keeper::{Who, GOAL};
use ratatui::Frame;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use self::data::View;
use self::screens::{account_name, on_accounts, screen_of, standing, Offers, Screen};
use crate::actions::TuiResult;
use crate::composer::Composer;
use crate::fx::Depth;
use crate::kit::{Cursor, Scroll};
use crate::{install_panic_hook, tells_keys_apart, Ending, Guard};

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
    /// Whether hx may use these accounts. With `stop`, what runs on those that are taken out ends.
    Select {
        boxes: BTreeMap<String, bool>,
        stop: bool,
    },
    /// Asks the tools which models they have.
    AskModels,
    /// Who the keeper is, as [`Want::read`] reads it. `None`: any account.
    Keeper(Option<String>),
    Start(String),
    Say(String),
    /// Goes back in the talk: these words stand in place of what the owner said there.
    SayInstead(String, String),
    /// Stops the keeper, and nothing else, until the owner writes.
    Interrupt,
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
    /// The panel of Tab, and what is chosen in it: its rows come and go.
    Menu(Item),
    /// Agents are at work on accounts that are to be taken out: what becomes of them.
    Leaving(Leaving),
    /// Who the keeper is: the chosen row, and what is set so far.
    Keeper(KeeperRow, Option<Want>),
    /// What the owner has said, the newest first, and the id of the chosen entry: they can go back
    /// there.
    Back(String),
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
    Keeper,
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
            Self::Keeper => "Keeper",
            Self::SomethingNew => "End this, start something new",
            Self::LeaveAtWork => "Leave, work goes on",
            Self::Leave => "Leave",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leaving {
    Finish,
    Stop,
    Back,
}

const LEAVING: [Leaving; 3] = [Leaving::Finish, Leaving::Stop, Leaving::Back];

impl Leaving {
    fn words(self) -> &'static str {
        match self {
            Self::Finish => "Let them finish",
            Self::Stop => "Stop them now, in every project",
            Self::Back => "Go back",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeeperRow {
    Account,
    Model,
    Effort,
}

const KEEPER_ROWS: [KeeperRow; 3] = [KeeperRow::Account, KeeperRow::Model, KeeperRow::Effort];

/// A row of the accounts: one that is there, or one to add.
enum AccountRow {
    There(Account),
    Add(ProviderKind),
}

impl AccountRow {
    fn id(&self) -> String {
        match self {
            Self::There(account) => account.id.clone(),
            Self::Add(vendor) => format!("add {vendor}"),
        }
    }
}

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
    /// The accounts stay in front until the owner goes on: there may be more than one to add.
    at_accounts: Option<By>,
    /// The boxes that the owner changed. They count when the owner goes on.
    boxes: BTreeMap<String, bool>,
    /// The sign-ins of this Mac are being looked for.
    looks: bool,
    chosen: Cursor,
    /// An account that was just connected: the next view has it.
    go_to: Option<String>,
    /// What each tool answered. `None`: nothing of use.
    models: BTreeMap<&'static str, Option<Vec<Model>>>,
    /// By the id of the account.
    asked: BTreeMap<String, Asked>,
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
            rewording: None,
            sent_rewording: None,
            esc_at: None,
            stops_next: false,
            new_line: "ctrl+j",
            front: Front::Nothing,
            at_accounts: None,
            boxes: BTreeMap::new(),
            looks: false,
            chosen: Cursor::default(),
            go_to: None,
            models: BTreeMap::new(),
            asked: BTreeMap::new(),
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
        if screen_of(&self.view) == Screen::Accounts {
            self.at_accounts = Some(By::Hx);
        }
        // Those that were asked about have ended meanwhile.
        if matches!(self.front, Front::Leaving(_)) && !self.somebody_leaves() {
            self.front = Front::Nothing;
        }
        let is_new = |a: &&Account| Some(&a.id) == self.go_to.as_ref();
        if self.all_accounts().any(|a| is_new(&a)) {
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

    /// While `looks`, the sign-ins of this Mac are being looked for.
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

    /// The accounts in sight whose tools have to be asked now. They count as asked then.
    pub fn to_ask(&mut self) -> Vec<Account> {
        if self.screen() != Some(Screen::Accounts) {
            return Vec::new();
        }
        let now = self.now;
        let is_due = |a: &&Account| match self.asked.get(&a.id) {
            None => true,
            Some(asked) => asked.done_at.is_some_and(|at| at + ASK_AGAIN <= now),
        };
        let due = self.all_accounts().filter(|a| a.signed_in).filter(is_due);
        let due: Vec<Account> = due.cloned().collect();
        for account in &due {
            self.asked.entry(account.id.clone()).or_default().done_at = None;
        }
        due
    }

    /// A tool has answered. Without an address the last one stays.
    pub fn show_address(&mut self, id: &str, address: Option<String>) {
        let asked = self.asked.entry(id.to_string()).or_default();
        asked.done_at = Some(self.now);
        asked.address = address.or(asked.address.take());
    }

    /// The owner has signed in.
    pub fn connected(&mut self, account: &Account) {
        // It may be somebody else now.
        self.asked.remove(&account.id);
        self.boxes.remove(&account.id);
        self.go_to = Some(account.id.clone());
        self.say(format!("{} is connected.", account_name(&account.id)), true);
    }

    /// Back to the goal, with the boxes as they are on record.
    pub fn leave_accounts(&mut self) {
        self.at_accounts = None;
        self.boxes.clear();
    }

    pub fn say(&mut self, words: String, is_good: bool) {
        self.note = Some(words);
        self.note_ends = is_good.then(|| self.now + GOOD_NEWS);
    }

    /// A decision is on its way.
    pub fn begin(&mut self, act: &Do) {
        self.busy = Some(match act {
            Do::Start(_) => "Copying the project",
            Do::Stop | Do::Interrupt => "Stopping",
            _ => "One moment",
        });
    }

    /// It is carried out, or it failed. What was typed for it then stands before what was typed
    /// since.
    pub fn end(&mut self, failed: Option<String>) {
        self.busy = None;
        let sent = take(&mut self.sent);
        let rewording = self.sent_rewording.take();
        let Some(why) = failed else {
            // What stood in the field before is there again.
            if let Some(rewording) = rewording {
                self.put_before(&rewording.before);
            }
            return;
        };
        match (&mut self.rewording, rewording) {
            // Meanwhile the field holds other words, meant for another place.
            (Some(open), None) if !sent.is_empty() => {
                let all = format!("{sent}\n{}", open.before);
                open.before = all.trim_end().to_string();
                return self.say(why, false);
            }
            (open, Some(failed)) => *open = Some(failed),
            _ => {}
        }
        self.put_before(&sent);
        self.say(why, false);
    }

    /// Puts words into the field, before what was typed since.
    fn put_before(&mut self, words: &str) {
        if !words.is_empty() {
            let all = format!("{words}\n{}", self.composer.text());
            self.composer = Composer::with(all.trim_end());
        }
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
        if self.at_accounts.is_none() {
            items.push(Item::Accounts);
            items.push(Item::Keeper);
        }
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

    fn all_accounts(&self) -> impl Iterator<Item = &Account> {
        self.view.accounts.iter().chain(&self.view.others)
    }

    fn account_rows(&self) -> Vec<AccountRow> {
        let mut there: Vec<Account> = self.all_accounts().cloned().collect();
        there.sort_by_key(|a| accounts::place(&a.id));
        let there = there.into_iter().map(AccountRow::There);
        there.chain(VENDORS.map(AccountRow::Add)).collect()
    }

    fn is_selected(&self, a: &Account) -> bool {
        self.boxes.get(&a.id).copied().unwrap_or(a.selected)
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
    fn turn(&self, row: KeeperRow, set: Option<Want>, by: isize) -> Option<Want> {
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

    /// What the owner has said, the newest first, and the goal at the end: the id of each, when it
    /// was, and the words.
    fn prompts(&self) -> Vec<(&str, Option<DateTime<Utc>>, &str)> {
        let said = self.view.messages.iter().rev();
        let said = said.filter(|m| m.who == Who::Owner);
        let said = said.map(|m| (m.id.as_str(), Some(m.at), m.text.as_str()));
        let goal = self.view.goal.as_deref().unwrap_or_default();
        said.chain([(GOAL, self.view.goal_at, goal)]).collect()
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
        // One decision at a time, but the owner can go on writing.
        let is_enter = key.code == KeyCode::Enter && key.modifiers.is_empty();
        let is_esc = key.code == KeyCode::Esc;
        let since = self.esc_at.take();
        let looks_back = match self.front {
            Front::Back(_) => true,
            Front::Nothing => is_esc && self.has_talk(),
            _ => false,
        };
        let decides =
            is_enter || is_esc || key.code == KeyCode::Tab || self.front != Front::Nothing;
        if self.busy.is_some() && decides && !looks_back {
            return None;
        }
        (self.note, self.note_ends) = (None, None);
        if self.front == Front::Nothing && is_esc && self.has_talk() {
            return self.esc(since);
        }
        match self.front.clone() {
            Front::Menu(chosen) => self.menu_key(key.code, chosen),
            Front::Leaving(chosen) => self.leaving_key(key.code, chosen),
            Front::Keeper(row, want) => self.keeper_key(key.code, row, want),
            Front::Back(chosen) => self.back_key(key.code, &chosen),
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

    /// Esc on the talk: once it stops the keeper, twice it goes back.
    fn esc(&mut self, since: Option<DateTime<Utc>>) -> Option<Do> {
        if let Some(rewording) = self.rewording.take() {
            self.composer = Composer::with(&rewording.before);
            return None;
        }
        if since.is_some_and(|at| self.now - at < TWICE) {
            self.front = Front::Back(self.prompts()[0].0.to_string());
            return None;
        }
        self.esc_at = Some(self.now);
        if screens::keeper_at_work(&self.view).is_some() {
            self.stops_next = true;
            return self.waiting();
        }
        if self.busy.is_none() {
            self.say("Esc once more goes back in the talk.".to_string(), true);
            // As long as it is true.
            self.note_ends = Some(self.now + TWICE);
        }
        None
    }

    fn back_key(&mut self, code: KeyCode, chosen: &str) -> Option<Do> {
        let prompts = self.prompts();
        let at = prompts.iter().position(|(of, ..)| *of == chosen);
        let at = at.unwrap_or(0);
        let entry = |at: usize| Front::Back(prompts[at.min(prompts.len() - 1)].0.to_string());
        match code {
            KeyCode::Up => self.front = entry(at.saturating_sub(1)),
            KeyCode::Down => self.front = entry(at + 1),
            KeyCode::Esc => self.front = Front::Nothing,
            KeyCode::Enter => {
                let (of, _, text) = prompts[at];
                let (of, text) = (of.to_string(), Composer::with(text));
                self.front = Front::Nothing;
                self.scroll = Scroll::default();
                let before = std::mem::replace(&mut self.composer, text);
                let before = before.text().to_string();
                self.rewording = Some(Rewording { of, before });
            }
            _ => {}
        }
        None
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
                self.at_accounts = Some(By::Owner);
                self.boxes.clear();
                self.chosen = Cursor::default();
                None
            }
            Item::Keeper => {
                let set = self.view.keeper.as_deref().and_then(Want::read);
                self.front = Front::Keeper(KeeperRow::Account, set);
                Some(Do::AskModels)
            }
            Item::SomethingNew => Some(Do::End),
            Item::Leave | Item::LeaveAtWork => Some(Do::Leave),
        }
    }

    fn screen_key(&mut self, key: KeyEvent) -> Option<Do> {
        let is_ready = screen_of(&self.view) != Screen::Accounts;
        match (self.screen(), key.code) {
            (_, KeyCode::Esc) if is_ready && self.at_accounts == Some(By::Owner) => {
                self.leave_accounts();
            }
            (_, KeyCode::Esc) => {}
            (_, KeyCode::Tab) => self.front = Front::Menu(Item::Back),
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
            self.sent_rewording = self.rewording.take();
            return Some(match (screen, &self.sent_rewording) {
                (Screen::Goal, _) => Do::Start(typed),
                (_, Some(rewording)) => Do::SayInstead(rewording.of.clone(), typed),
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
        let ids: Vec<String> = rows.iter().map(AccountRow::id).collect();
        self.chosen.follow(&ids);
        let row = &rows[self.chosen.index()];
        match (code, row) {
            (KeyCode::Up, _) => self.chosen.step(&ids, -1),
            (KeyCode::Down, _) => self.chosen.step(&ids, 1),
            (KeyCode::Char(' '), AccountRow::There(a)) => {
                self.boxes.insert(a.id.clone(), !self.is_selected(a));
            }
            (KeyCode::Enter, AccountRow::Add(vendor)) => {
                return Some(Do::SignIn {
                    vendor: *vendor,
                    account: None,
                });
            }
            (KeyCode::Enter, AccountRow::There(a)) if self.is_selected(a) && !a.signed_in => {
                return Some(Do::SignIn {
                    vendor: a.vendor,
                    account: Some(a.id.clone()),
                });
            }
            (KeyCode::Enter, AccountRow::There(_)) => return self.accounts_done(),
            _ => self.scroll_key(code),
        }
        None
    }

    /// An account that can be used is selected.
    fn can_go_on(&self) -> bool {
        let mut all = self.all_accounts();
        all.any(|a| a.signed_in && self.is_selected(a))
    }

    fn accounts_done(&mut self) -> Option<Do> {
        if !self.can_go_on() {
            let words = "Select an account first, with the space bar.";
            self.say(words.to_string(), false);
            return None;
        }
        let boxes = self.new_boxes();
        if boxes.is_empty() {
            self.leave_accounts();
            return None;
        }
        if self.somebody_leaves() {
            self.front = Front::Leaving(Leaving::Finish);
            return None;
        }
        Some(Do::Select { boxes, stop: false })
    }

    fn somebody_leaves(&self) -> bool {
        on_accounts(&self.view, &self.new_boxes()).next().is_some()
    }

    /// The boxes that are not as on record.
    fn new_boxes(&self) -> BTreeMap<String, bool> {
        let is_new = |a: &&Account| self.is_selected(a) != a.selected;
        let new = self.all_accounts().filter(is_new);
        new.map(|a| (a.id.clone(), !a.selected)).collect()
    }

    fn leaving_key(&mut self, code: KeyCode, chosen: Leaving) -> Option<Do> {
        let at = chosen as usize;
        match code {
            KeyCode::Up => self.front = Front::Leaving(LEAVING[at.saturating_sub(1)]),
            KeyCode::Down => self.front = Front::Leaving(LEAVING[(at + 1).min(2)]),
            KeyCode::Esc => self.front = Front::Nothing,
            KeyCode::Enter => {
                self.front = Front::Nothing;
                let boxes = self.new_boxes();
                let stop = chosen == Leaving::Stop;
                return (chosen != Leaving::Back).then_some(Do::Select { boxes, stop });
            }
            _ => {}
        }
        None
    }

    fn keeper_key(&mut self, code: KeyCode, row: KeeperRow, want: Option<Want>) -> Option<Do> {
        let at = row as usize;
        self.front = match code {
            KeyCode::Up => Front::Keeper(KEEPER_ROWS[at.saturating_sub(1)], want),
            KeyCode::Down => Front::Keeper(KEEPER_ROWS[(at + 1).min(2)], want),
            KeyCode::Left => Front::Keeper(row, self.turn(row, want, -1)),
            KeyCode::Right => Front::Keeper(row, self.turn(row, want, 1)),
            KeyCode::Esc => Front::Nothing,
            KeyCode::Enter => {
                self.front = Front::Nothing;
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
            _ => {}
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
    /// The sign-ins of this Mac are found, with the records as they are then.
    Looked(io::Result<View>),
    Models(ProviderKind, Option<Vec<Model>>),
    /// What the tool of an account said about it. What is used of it is on record then.
    Address(String, Option<String>),
    /// How a decision went, with the records as they are after it.
    Did(Result<Outcome, String>, io::Result<View>),
}

/// What to show after a decision was carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// The next screen says it.
    Seen,
    Sent,
    /// The accounts are as the owner wants them.
    Selected,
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
    app.show_looking(true);
    look_here(&w, &tell);
    let mut guard = Guard::enter()?;
    // The mouse stays with the terminal, so that a path on the screen can be copied.
    guard.toggle_mouse()?;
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
    while !ending.asked.load(Ordering::Relaxed) {
        outside.hear(&mut app);
        app.now = Utc::now();
        outside.ask_accounts(&mut app);
        if let Some(act) = app.waiting() {
            outside.start(&mut app, act);
        }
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
                let done = sign_in(&mut guard, &outside.w.root, vendor, account.as_deref())?;
                // The owner was away for a while, and what they typed was for the tool.
                app.now = Utc::now();
                while event::poll(Duration::ZERO)? {
                    event::read()?;
                }
                match done {
                    Ok(account) => app.connected(&account),
                    Err(words) => app.say(words, false),
                }
                let _ = outside.look.send(());
            }
            Some(Do::AskModels) => outside.ask_models(&mut app),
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
                News::Looked(view) => {
                    app.show_looking(false);
                    self.take_in(app, view);
                }
                News::Models(vendor, models) => app.show_models(vendor, models),
                News::Address(id, address) => app.show_address(&id, address),
                News::Did(outcome, view) => {
                    app.end(outcome.as_ref().err().cloned());
                    match outcome {
                        Ok(Outcome::Seen) | Err(_) => {}
                        Ok(Outcome::Sent) => app.say("Sent.".to_string(), true),
                        Ok(Outcome::Selected) => app.leave_accounts(),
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

    /// Asks the tools of the accounts in sight whose they are and how much of them is used.
    fn ask_accounts(&self, app: &mut App) {
        for account in app.to_ask() {
            let (root, tell) = (self.w.root.clone(), self.tell.clone());
            let look = self.look.clone();
            std::thread::spawn(move || {
                std::thread::scope(|both| {
                    // Without an answer the last reading stays.
                    let _ = both.spawn(|| accounts::read_limits(&root, &account).is_ok());
                    let address = accounts::address(&root, &account).ok().flatten();
                    let _ = tell.send(News::Address(account.id.clone(), address));
                });
                let _ = look.send(());
            });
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

/// Looks for the sign-ins that the tools have on this Mac.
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
            "The sign-in of {} opens now. hx does not see your password. If a window about \
             a keychain appears, press Cancel.\n",
            shown(vendor)
        );
        // Whether it worked is asked of the tool, not read from how the login ended.
        let _ = connecting.login.status();
        connecting.finish()
    })?;
    Ok(done.map_err(|e| whole_line(&e)))
}

fn carry_out(root: &Path, project: &Path, view: &View, act: Do) -> Result<Outcome, String> {
    if let Do::Start(words) = act {
        let made = start_goal(root, project, &words);
        return made.map(|_| Outcome::Seen).map_err(|e| {
            let why = last_line(&plain(e));
            format!("I could not copy the project: {why}. Nothing was changed.")
        });
    }
    if let Do::Select { boxes, stop } = act {
        let done = accounts::select(root, &boxes, stop);
        return done.map(|()| Outcome::Selected).map_err(|e| whole_line(&e));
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
        Do::Say(text) => {
            let instead_of = None;
            send(home, decide(OwnerDecision::Say { text, instead_of }))?;
            Ok(Outcome::Sent)
        }
        Do::SayInstead(of, text) => {
            let instead_of = Some(of);
            send(home, decide(OwnerDecision::Say { text, instead_of }))?;
            Ok(Outcome::Sent)
        }
        Do::Interrupt => send(home, OwnerCommand::Interrupt).map(|()| Outcome::Seen),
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
        Do::Leave
        | Do::SignIn { .. }
        | Do::Select { .. }
        | Do::AskModels
        | Do::Keeper(_)
        | Do::Start(_) => Ok(Outcome::Seen),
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
