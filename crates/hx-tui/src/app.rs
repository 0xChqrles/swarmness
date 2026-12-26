//! State of the screen and what keys, clicks and answers do to it.
//!
//! Three rules hold everywhere:
//! - a key that moves never writes. What writes is first *armed*: the footer says what will
//!   happen, and Enter does it. An armed act carries the record it was made for, so nothing that
//!   changes underneath can redirect it;
//! - the ledger is read and written on another thread, and the screen never waits;
//! - what was typed is kept until it has been recorded.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use hx_bench::common::BenchError;
use hx_bench::supervisor::write_stop_file;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::actions::{self, Act, TuiError, TuiResult};
use crate::composer::Composer;
use crate::data::{self, now_secs, Snapshot};
use crate::fx::Depth;
use crate::kit::Scroll;
use crate::landscape::Fact;
use crate::text::clean;
use crate::theme;
use crate::ui;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Range,
    Feed,
    Decide,
    Strategist,
    Legs,
    System,
}

impl View {
    pub const ALL: [View; 6] = [
        View::Range,
        View::Feed,
        View::Decide,
        View::Strategist,
        View::Legs,
        View::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Range => "Goal",
            Self::Feed => "Feed",
            Self::Decide => "Decide",
            Self::Strategist => "Strategist",
            Self::Legs => "Legs",
            Self::System => "System",
        }
    }

    pub fn step(self, by: isize) -> Self {
        let n = Self::ALL.len() as isize;
        Self::ALL[(self as isize + by).rem_euclid(n) as usize]
    }
}

/// What a click stands for. Every drawn control registers one with [`App::hit`].
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    Go(View),
    /// Select a row of the current view; a second click opens it.
    Select(String),
    /// Same as pressing this key.
    Press(KeyCode),
    /// Show the page of a record.
    Open(String),
    /// Go where this waiting item is decided.
    Decide(String),
    Arm(Box<Act>),
    /// Swallows the click, so what is under an overlay stays out of reach.
    Nothing,
}

/// What stands in front of the view. The last one gets the keys.
#[derive(Debug, Clone, PartialEq)]
pub enum Overlay {
    Help(Scroll),
    Palette(ui::palette::State),
    Record(ui::record::State),
    Log(Scroll),
    /// Asks before stopping, or before clearing a stop: the question that was on screen is the
    /// one that gets answered.
    Stop {
        clear: bool,
        /// When it was asked.
        since: f64,
    },
}

/// What the text being typed is for. Each keeps its own draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    Talk,
    Debrief {
        leg: String,
    },
    Reject {
        proposal: String,
    },
    Reopen {
        target: String,
    },
    /// Filters the feed as it is typed.
    Find,
}

impl Purpose {
    fn draft_key(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Armed {
    pub act: Act,
    pub since: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Done,
    /// Stays until a key is pressed.
    Fail,
}

impl Tone {
    pub fn mark(self) -> (&'static str, Color) {
        match self {
            Self::Plain => ("·", theme::MUTE),
            Self::Done => ("✓", theme::INK),
            Self::Fail => ("×", theme::STOP),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub tone: Tone,
    pub text: String,
    pub since: f64,
    /// Clock time, for the log.
    pub at: f64,
}

/// A result that just came in. The range celebrates it.
#[derive(Debug, Clone, PartialEq)]
pub struct Moment {
    pub pool: usize,
    pub id: String,
    pub gain: f64,
    /// The leg reported something nobody expected.
    pub surprise: bool,
    pub since: f64,
}

#[derive(Debug)]
enum Answer {
    Loaded(Result<Box<Snapshot>, String>),
    Acted(Box<Act>, TuiResult<String>, Result<Box<Snapshot>, String>),
    /// The work ended in a panic. Whether an act was recorded is for the next read to say.
    Broke,
}

/// Seconds an armed act waits for its Enter.
const ARMED_FOR: f64 = 10.0;
/// Seconds before Enter counts.
const ARMED_AFTER: f64 = 0.15;
/// A key held down repeats, and terminals do not say so. Two Enters closer than this are one, and
/// what the first one got ready needs a second one that is clearly apart. The same for clicks.
const REPEAT: f64 = 0.12;
const APART: f64 = 0.6;
const NOTE_FOR: f64 = 6.0;
/// Seconds without a touch before the picture comes to rest, and how long that takes.
const SETTLES_AFTER: f64 = 12.0;
const SETTLES_IN: f64 = 6.0;

pub struct App {
    pub home: PathBuf,
    pub demo: bool,
    pub quit: bool,
    pub view: View,
    pub snap: Snapshot,
    /// Why the last read failed. The picture on screen is older than it looks while this is set.
    pub stale: Option<String>,
    pub depth: Depth,
    /// Off with `HX_TUI_MOTION=off`: nothing moves except what changed.
    pub motion: bool,

    /// Seconds since the start, the clock of every animation.
    pub time: f64,
    /// Clock of what only moves for its own sake. It slows down and stops when nobody touches
    /// anything, so a screen left open costs nothing.
    pub ambient: f64,
    touched: f64,
    pub overlays: Vec<Overlay>,
    pub composer: Option<(Purpose, Composer)>,
    /// Counts what was ever armed: the same act armed again is still a new one.
    armings: u64,
    pub armed: Option<Armed>,
    pub busy: Option<(Act, f64)>,
    pub note: Option<Note>,
    pub log: Vec<Note>,
    pub moment: Option<Moment>,
    /// The owner asked for the demo from the welcome page.
    pub demo_wanted: bool,
    /// Text to put on the clipboard of the terminal.
    pub copy: Option<String>,
    /// When the owner last looked, in seconds since the epoch.
    pub seen: Option<f64>,

    pub range: ui::range::State,
    pub feed: ui::feed::State,
    pub decide: ui::decide::State,
    pub strategist: ui::strategist::State,
    pub legs: ui::legs::State,
    pub system: ui::system::State,

    /// Set by the drawing code when the view changes.
    pub(crate) before: Option<Buffer>,
    pub(crate) last: Option<Buffer>,
    pub(crate) entered: f64,
    hits: Vec<(Rect, Intent)>,
    hover: Option<(u16, u16)>,
    drafts: BTreeMap<String, Composer>,
    /// Work on this thread instead of another one. For tests.
    inline: bool,
    loading: bool,
    /// The first picture is still being read.
    pub opening: bool,
    /// Leaves as soon as the act under way is answered.
    leaving: bool,
    /// A stop asked for while something else was being recorded.
    queued: Option<Act>,
    /// The owner asked for this read, so a failure is said again.
    asked: bool,
    last_enter: f64,
    load_began: Instant,
    load_took: Duration,
    stamp: (u64, u128, bool),
    checked: f64,
    demo_ticks: u64,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
}

impl App {
    /// Ready to draw at once. The first read happens on another thread, like all the others.
    pub fn open_home(home: PathBuf, demo: bool) -> Self {
        let mut app = Self::empty(home, demo);
        app.opening = true;
        app.refresh();
        app
    }

    /// Reads the ledger before it returns. Every later read happens on another thread.
    pub fn new(home: PathBuf, demo: bool) -> Self {
        let mut app = Self::empty(home, demo);
        let read = data::load(&app.home).map(Box::new);
        app.take_snapshot(read);
        app
    }

    fn empty(home: PathBuf, demo: bool) -> Self {
        let (tx, rx) = channel();
        let seen = if demo {
            Some(now_secs(Utc::now()) - 14.0 * 3600.0)
        } else {
            read_seen(&home)
        };
        Self {
            stamp: data::stamp(&home),
            home,
            demo,
            quit: false,
            view: View::Range,
            snap: Snapshot::empty(),
            stale: None,
            depth: Depth::True,
            motion: true,
            time: 0.0,
            ambient: 0.0,
            touched: 0.0,
            overlays: Vec::new(),
            composer: None,
            armings: 0,
            armed: None,
            busy: None,
            note: None,
            log: Vec::new(),
            moment: None,
            demo_wanted: false,
            copy: None,
            seen,
            range: Default::default(),
            feed: Default::default(),
            decide: Default::default(),
            strategist: Default::default(),
            legs: Default::default(),
            system: Default::default(),
            before: None,
            last: None,
            entered: -10.0,
            hits: Vec::new(),
            hover: None,
            drafts: BTreeMap::new(),
            inline: false,
            loading: false,
            opening: false,
            leaving: false,
            queued: None,
            asked: false,
            last_enter: f64::NEG_INFINITY,
            load_began: Instant::now(),
            load_took: Duration::ZERO,
            checked: 0.0,
            demo_ticks: 0,
            tx,
            rx,
        }
    }

    /// Same, with every read and write done before the call returns.
    pub fn inline(home: PathBuf, demo: bool) -> Self {
        Self {
            inline: true,
            ..Self::new(home, demo)
        }
    }

    /// Seconds since the epoch.
    pub fn now(&self) -> f64 {
        now_secs(Utc::now())
    }

    pub fn hit(&mut self, area: Rect, intent: Intent) {
        self.hits.push((area, intent));
    }

    pub(crate) fn clear_hits(&mut self) {
        self.hits.clear();
    }

    pub fn hits(&self) -> &[(Rect, Intent)] {
        &self.hits
    }

    /// Is the pointer over this area?
    pub fn hovers(&self, area: Rect) -> bool {
        self.hover.is_some_and(|p| area.contains(p.into()))
    }

    pub fn is_armed(&self, test: impl Fn(&Act) -> bool) -> bool {
        self.armed.as_ref().is_some_and(|a| test(&a.act))
    }

    // ------------------------------------------------------------------ time

    /// Moves every clock on by `dt` seconds and takes in what other threads finished.
    pub fn tick(&mut self, dt: f64) {
        // Time spent away (a suspended terminal) must not make a message vanish unseen, and
        // nothing that was armed before may survive it.
        self.time += dt.clamp(0.0, 1.5);
        if dt > 2.0 {
            self.disarm();
        }
        self.ambient += dt.clamp(0.0, 0.25) * self.liveliness();
        while let Ok(answer) = self.rx.try_recv() {
            self.receive(answer);
        }
        if self
            .armed
            .as_ref()
            .is_some_and(|a| self.time - a.since > ARMED_FOR)
        {
            self.armed = None;
        }
        if self
            .note
            .as_ref()
            .is_some_and(|n| n.tone != Tone::Fail && self.time - n.since > NOTE_FOR)
        {
            self.note = None;
        }
        if self
            .moment
            .as_ref()
            .is_some_and(|m| self.time - m.since > 6.0)
        {
            self.moment = None;
        }
        ui::range::tick(self, dt.clamp(0.0, 0.25));
    }

    /// 1 while the owner is here, down to 0 after a while without a key or a click.
    fn liveliness(&self) -> f64 {
        if self.motion {
            (1.0 - (self.time - self.touched - SETTLES_AFTER) / SETTLES_IN).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Frames a second worth drawing right now.
    pub fn frame_rate(&self) -> f64 {
        let fresh = self.time - self.entered < 0.6
            || self.moment.is_some()
            || self.armed.is_some()
            || self.busy.is_some()
            || self.range.is_moving();
        if fresh {
            30.0
        } else if self.liveliness() > 0.0 {
            12.0
        } else {
            1.0
        }
    }

    /// Is the text cursor lit now?
    pub fn blink(&self) -> bool {
        self.liveliness() == 0.0 || (self.time * 1.6).fract() < 0.6
    }

    /// The ledger is there and no picture of it could ever be read.
    pub fn is_unreadable(&self) -> bool {
        self.stale.is_some() && self.snap.status.is_none()
    }

    /// Reads the ledger again if anything was written, and now and then because time passes.
    pub fn refresh_if_changed(&mut self) {
        // A large ledger takes a while to read: leave the disk and the processor to the swarm.
        if self.load_began.elapsed() < self.load_took * 6 {
            return;
        }
        let stamp = data::stamp(&self.home);
        if stamp != self.stamp || self.time - self.checked > 15.0 {
            self.refresh();
        }
    }

    pub fn refresh(&mut self) {
        if self.loading {
            return;
        }
        self.stamp = data::stamp(&self.home);
        self.checked = self.time;
        let home = self.home.clone();
        self.loading = true;
        self.load_began = Instant::now();
        self.start(move || Answer::Loaded(data::load(&home).map(Box::new)));
    }

    fn start(&mut self, work: impl FnOnce() -> Answer + Send + 'static) {
        if self.inline {
            let answer = work();
            self.receive(answer);
        } else {
            let tx = self.tx.clone();
            thread::spawn(move || {
                let answer = catch_unwind(AssertUnwindSafe(work)).unwrap_or(Answer::Broke);
                let _ = tx.send(answer);
            });
        }
    }

    fn receive(&mut self, answer: Answer) {
        match answer {
            Answer::Broke => {
                self.loading = false;
                self.opening = false;
                self.busy = None;
                self.leaving = false;
                self.stale = Some("the reader failed".to_string());
                self.say(
                    Tone::Fail,
                    "Something broke while working on the ledger. Press r to read it again",
                );
            }
            Answer::Loaded(read) => {
                self.loading = false;
                self.load_took = self.load_began.elapsed();
                self.take_snapshot(read);
            }
            Answer::Acted(act, result, read) => {
                self.busy = None;
                let done = result.is_ok();
                self.take_snapshot(read);
                match result {
                    Ok(message) => {
                        self.after(&act);
                        self.say(Tone::Done, message);
                    }
                    Err(_) if *act == Act::Stop && self.is_stopped() => self.say(
                        Tone::Fail,
                        "STOP is in place, but the harness has not confirmed that the legs ended",
                    ),
                    Err(TuiError::Bench(BenchError::ResultUnknown(_))) => self.say(
                        Tone::Fail,
                        "Not known yet if it was done. Look before you ask again",
                    ),
                    Err(why) => self.say(Tone::Fail, format!("Not done: {why}")),
                }
                if let Some(next) = self.queued.take() {
                    self.perform(next);
                } else if std::mem::take(&mut self.leaving) {
                    self.quit = done;
                }
            }
        }
    }

    /// Leaves, but not before the act under way is answered. Asked twice, it leaves at once.
    pub fn leave_when_done(&mut self) {
        if self.busy.is_none() || self.leaving {
            self.quit = true;
        } else {
            self.leaving = true;
            self.say(
                Tone::Plain,
                "Leaving once the answer is here. Again to leave now",
            );
        }
    }

    fn take_snapshot(&mut self, read: Result<Box<Snapshot>, String>) {
        let first = std::mem::take(&mut self.opening);
        let asked = std::mem::take(&mut self.asked);
        let snap = match read {
            Ok(snap) if self.snap.initialized && !snap.initialized => {
                Err("the ledger is no longer there".to_string())
            }
            other => other,
        };
        let snap = match snap {
            Ok(snap) => *snap,
            Err(e) => {
                if asked || self.stale.as_ref() != Some(&e) {
                    self.say(
                        Tone::Fail,
                        format!("The ledger could not be read, this is the last picture: {e}"),
                    );
                }
                self.snap.initialized = true;
                self.stale = Some(e);
                return;
            }
        };
        if first {
            // Whatever moved while nothing was on screen moved for nobody.
            self.entered = self.time;
        }
        // A read that started earlier must not undo a later one.
        if snap.read_at < self.snap.read_at {
            return;
        }
        self.stale = None;
        let known: std::collections::BTreeSet<&str> = self
            .snap
            .landscape
            .records
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        if self.snap.initialized {
            self.moment = snap
                .landscape
                .records
                .iter()
                .rev()
                .filter(|r| !known.contains(r.id.as_str()))
                .find_map(|r| match &r.fact {
                    Fact::Ruled {
                        outcome, mean, leg, ..
                    } if outcome == "accepted" => Some(Moment {
                        pool: r.pool,
                        id: r.id.clone(),
                        gain: *mean,
                        surprise: snap.surprised(leg),
                        since: self.time,
                    }),
                    _ => None,
                })
                .or(self.moment.take());
        }
        self.snap = snap;
        // The leg on screen may have ended meanwhile.
        self.legs.detail = None;
    }

    // ------------------------------------------------------------ messages

    pub fn say(&mut self, tone: Tone, text: impl Into<String>) {
        let note = Note {
            tone,
            text: clean(&text.into()).replace('\n', " "),
            since: self.time,
            at: self.now(),
        };
        self.log.push(note.clone());
        if self.log.len() > 200 {
            self.log.remove(0);
        }
        self.note = Some(note);
    }

    // ---------------------------------------------------------------- acts

    /// Gets `act` ready. Nothing happens before [`App::confirm`].
    pub fn arm(&mut self, act: Act) {
        if !self.snap.initialized {
            self.say(
                Tone::Fail,
                "There is no ledger here yet, so there is nothing to change",
            );
            return;
        }
        if self.is_unreadable() {
            self.say(Tone::Fail, "The ledger could not be read. r reads it again");
            return;
        }
        if self.is_recording() {
            return;
        }
        self.note = None;
        self.armings += 1;
        self.armed = Some(Armed {
            act,
            since: self.time,
        });
    }

    /// One act at a time. Says so when another one is still under way.
    fn is_recording(&mut self) -> bool {
        if self.busy.is_some() {
            self.say(
                Tone::Plain,
                "One thing at a time: the last decision is still being recorded",
            );
        }
        self.busy.is_some()
    }

    pub fn disarm(&mut self) {
        self.armed = None;
    }

    pub fn confirm(&mut self) {
        if self
            .armed
            .as_ref()
            .is_some_and(|a| self.time - a.since < ARMED_AFTER)
        {
            return;
        }
        if let Some(armed) = self.armed.take() {
            self.perform(armed.act);
        }
    }

    /// Carries out `act` on another thread, then reads the ledger again.
    pub fn perform(&mut self, act: Act) {
        // The file that stops everything is written first and from here: nothing may stand
        // between the owner and a stop.
        if act == Act::Stop {
            if let Err(e) = write_stop_file(&self.home) {
                self.say(Tone::Fail, format!("STOP could not be written: {e}"));
                return;
            }
            if self.busy.is_some() {
                self.queued = Some(act);
                self.say(Tone::Done, "STOP is in place. Its record follows");
                return;
            }
        }
        if self.is_recording() {
            return;
        }
        self.note = None;
        self.busy = Some((act.clone(), self.time));
        let (home, demo) = (self.home.clone(), self.demo);
        self.start(move || {
            let result = actions::run(&home, demo, &act);
            let read = data::load(&home).map(Box::new);
            Answer::Acted(Box::new(act), result, read)
        });
    }

    /// Bookkeeping once an act is in the ledger.
    fn after(&mut self, act: &Act) {
        match act {
            Act::Talk { .. } => self.forget_draft(&Purpose::Talk),
            Act::Debrief { leg, .. } => {
                self.forget_draft(&Purpose::Debrief { leg: leg.clone() });
                self.legs.talk_scroll_to_end = true;
            }
            Act::RejectProposal { id, .. } => self.forget_draft(&Purpose::Reject {
                proposal: id.clone(),
            }),
            Act::Approve(a) => ui::decide::move_on(self, a.id()),
            Act::Reopen { target, .. } => self.forget_draft(&Purpose::Reopen {
                target: target.clone(),
            }),
            _ => {}
        }
    }

    pub fn demo_tick(&mut self) {
        if self.demo && !self.is_recording() {
            self.perform(Act::DemoTick { n: self.demo_ticks });
            self.demo_ticks += 1;
        }
    }

    // -------------------------------------------------------------- typing

    /// Opens the editor, with what was left in it last time.
    pub fn compose(&mut self, purpose: Purpose) {
        self.disarm();
        let draft = self.drafts.remove(&purpose.draft_key()).unwrap_or_default();
        self.composer = Some((purpose, draft));
    }

    pub fn is_composing(&self, test: impl Fn(&Purpose) -> bool) -> bool {
        self.composer.as_ref().is_some_and(|(p, _)| test(p))
    }

    pub fn draft(&self, purpose: &Purpose) -> Option<&Composer> {
        self.drafts.get(&purpose.draft_key())
    }

    /// Puts the text away, unless it only filters a list. The draft is kept.
    pub(crate) fn put_text_away(&mut self) {
        if self.is_composing(|p| *p != Purpose::Find) {
            self.close_composer();
        }
    }

    fn close_composer(&mut self) {
        if let Some((purpose, composer)) = self.composer.take() {
            if !composer.text().trim().is_empty() {
                self.drafts.insert(purpose.draft_key(), composer);
            }
        }
    }

    fn forget_draft(&mut self, purpose: &Purpose) {
        self.drafts.remove(&purpose.draft_key());
    }

    fn submit(&mut self) {
        let Some((purpose, composer)) = &self.composer else {
            return;
        };
        let (purpose, text) = (purpose.clone(), composer.text().trim().to_string());
        // The box stays open with its text while something else is being recorded.
        if purpose != Purpose::Find && self.is_recording() {
            return;
        }
        let goal = self.snap.goal.as_ref().map(|g| g.id.clone());
        let act = match purpose {
            Purpose::Find => {
                self.close_composer();
                return;
            }
            Purpose::Reject { proposal } => Act::RejectProposal {
                id: proposal,
                reason: text,
            },
            _ if text.is_empty() => return,
            Purpose::Talk => {
                let Some(goal) = goal else { return };
                self.strategist.said(&text, self.now());
                Act::Talk {
                    goal,
                    provider: self.snap.strategist.provider.clone(),
                    text,
                }
            }
            Purpose::Debrief { leg } => Act::Debrief { leg, text },
            Purpose::Reopen { target } => Act::Reopen {
                target,
                reason: text,
            },
        };
        // The draft goes once the act is recorded, not before.
        self.close_composer();
        self.overlays.clear();
        self.perform(act);
    }

    // -------------------------------------------------------------- moving

    pub fn go(&mut self, view: View) {
        if self.view != view {
            self.disarm();
            self.close_composer();
            self.view = view;
            self.legs.back = None;
            self.before = self.last.take();
            self.entered = self.time;
        }
    }

    /// Opens the page of a record, on top of whatever is there.
    pub fn open(&mut self, id: &str) {
        if self.snap.leg(id).is_some() {
            return ui::legs::show_from(self, id);
        }
        match ui::record::State::load(self, id) {
            Some(state) => {
                self.disarm();
                self.overlays.push(Overlay::Record(state));
            }
            None => self.say(Tone::Plain, format!("There is no page for {id}")),
        }
    }

    /// Goes to the place where a waiting item is decided, with that item selected.
    pub fn decide_on(&mut self, key: &str) {
        self.overlays.clear();
        self.put_text_away();
        self.go(View::Decide);
        ui::decide::show(self, key);
    }

    // ---------------------------------------------------------------- keys

    pub fn paste(&mut self, text: &str) {
        self.touched = self.time;
        let left_out = if let Some(Overlay::Palette(p)) = self.overlays.last_mut() {
            p.query.insert(&text.replace(['\n', '\r'], " "))
        } else if let Some((_, composer)) = &mut self.composer {
            composer.insert(text)
        } else {
            0 // Anywhere else a paste is not a command.
        };
        if left_out > 0 {
            self.say(
                Tone::Fail,
                format!("The end does not fit: {left_out} characters were left out"),
            );
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        self.touched = self.time;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.leave_when_done();
            return;
        }
        let writing =
            self.composer.is_some() || matches!(self.overlays.last(), Some(Overlay::Palette(_)));
        if key.modifiers.contains(KeyModifiers::ALT) && !writing {
            // Esc and the next key, read together on a slow line. Only the Esc is safe to follow.
            self.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            return;
        }
        let mut apart = true;
        if key.code == KeyCode::Enter && key.modifiers.is_empty() {
            let gap = self.time - std::mem::replace(&mut self.last_enter, self.time);
            if gap < REPEAT {
                return;
            }
            apart = gap >= APART;
        } else {
            self.last_enter = f64::NEG_INFINITY;
        }
        if self
            .note
            .as_ref()
            .is_some_and(|n| n.tone == Tone::Fail && self.time - n.since > 0.8)
        {
            self.note = None;
        }
        if ctrl && key.code == KeyCode::Char('p') {
            if matches!(self.overlays.last(), Some(Overlay::Palette(_))) {
                self.overlays.pop();
            } else {
                self.disarm();
                self.overlays.push(Overlay::Palette(Default::default()));
            }
            return;
        }
        // The one editor that stands on a page is the reason to reopen what the page shows.
        let editing = self.composer.is_some()
            && match self.overlays.last() {
                None => true,
                Some(Overlay::Record(s)) => ui::record::is_reopening(self, s.id()),
                Some(_) => false,
            };
        if let Some(top) = self.overlays.last().filter(|_| !editing).cloned() {
            self.overlay_key(&top, key);
            return;
        }
        if editing {
            match key.code {
                KeyCode::Esc => self.close_composer(),
                KeyCode::Enter if key.modifiers.is_empty() => {
                    if key.kind == KeyEventKind::Press && apart {
                        self.submit();
                    }
                }
                _ => {
                    if let Some((_, composer)) = &mut self.composer {
                        composer.key(key);
                    }
                }
            }
            return;
        }
        if self.armed.is_some() {
            match key.code {
                KeyCode::Enter => {
                    if key.kind == KeyEventKind::Press && apart {
                        self.confirm();
                    }
                    return;
                }
                KeyCode::Esc => {
                    self.disarm();
                    return;
                }
                _ => {}
            }
        }
        let (was_armed, before) = (self.armed.is_some(), self.armings);
        if !ctrl && self.view_key(key) {
            // Any other key lets go of what was armed, unless it armed something itself.
            if was_armed && self.armings == before {
                self.disarm();
            }
            return;
        }
        self.disarm();
        if !ctrl {
            self.global_key(key);
        }
    }

    fn view_key(&mut self, key: KeyEvent) -> bool {
        if self.opening || self.is_unreadable() {
            return false;
        }
        if !self.snap.initialized {
            return ui::welcome::key(self, key);
        }
        match self.view {
            View::Range => ui::range::key(self, key),
            View::Feed => ui::feed::key(self, key),
            View::Decide => ui::decide::key(self, key),
            View::Strategist => ui::strategist::key(self, key),
            View::Legs => ui::legs::key(self, key),
            View::System => ui::system::key(self, key),
        }
    }

    fn global_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char(c @ '1'..='6') => self.go(View::ALL[c as usize - '1' as usize]),
            KeyCode::Tab => self.go(self.view.step(1)),
            KeyCode::BackTab => self.go(self.view.step(-1)),
            KeyCode::Char('?') => self.overlays.push(Overlay::Help(Default::default())),
            KeyCode::Char(':') => self.overlays.push(Overlay::Palette(Default::default())),
            KeyCode::Char('!') => self.overlays.push(Overlay::Log(Default::default())),
            KeyCode::Char('S') if self.snap.initialized => self.ask_to_stop(),
            KeyCode::Char('d') if self.snap.initialized => self.go(View::Decide),
            KeyCode::Char('r') => {
                self.asked = true;
                self.refresh();
                if self.stale.is_none() {
                    self.say(Tone::Plain, "Reading the ledger again");
                }
            }
            KeyCode::Char('t') if self.demo => self.demo_tick(),
            KeyCode::Char('y') => {
                if let Some(id) = ui::focused_id(self) {
                    self.say(Tone::Plain, format!("Copied {id}"));
                    self.copy = Some(id);
                } else {
                    self.say(Tone::Plain, "Nothing here has an id");
                }
            }
            KeyCode::Char('q') if key.kind == KeyEventKind::Press => self.leave_when_done(),
            KeyCode::Esc => self.note = None,
            _ => {}
        }
    }

    fn overlay_key(&mut self, top: &Overlay, key: KeyEvent) {
        match top {
            Overlay::Palette(_) => ui::palette::key(self, key),
            Overlay::Record(_) => ui::record::key(self, key),
            Overlay::Help(_) | Overlay::Log(_) => ui::help::key(self, key),
            Overlay::Stop { clear, since } => match key.code {
                // A pasted word may hold both S and y. Only the safe direction is immediate.
                KeyCode::Char('y') if *clear && self.time - since < APART => {}
                KeyCode::Char('y') if key.kind == KeyEventKind::Press => {
                    self.overlays.pop();
                    self.perform(if *clear { Act::ClearStop } else { Act::Stop });
                }
                KeyCode::Esc | KeyCode::Char('n' | 'q') => {
                    self.overlays.pop();
                }
                _ => {}
            },
        }
    }

    /// Asks whether to stop everything, or to clear the stop when there is one.
    pub fn ask_to_stop(&mut self) {
        self.disarm();
        let clear = self.is_stopped();
        self.overlays.push(Overlay::Stop {
            clear,
            since: self.time,
        });
    }

    /// Asks the disk, not the last picture: this one must never be wrong.
    pub fn is_stopped(&self) -> bool {
        self.home.join("STOP").exists()
    }

    // --------------------------------------------------------------- mouse

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        let at = (mouse.column, mouse.row);
        self.hover = Some(at);
        self.touched = self.time;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self.hits.iter().rev().find(|(r, _)| r.contains(at.into()));
                match hit.map(|(_, i)| i.clone()) {
                    Some(intent) => self.follow(intent),
                    None if !self.overlays.is_empty() => {
                        self.overlays.pop();
                    }
                    None => self.disarm(),
                }
            }
            MouseEventKind::ScrollDown => self.scroll(1),
            MouseEventKind::ScrollUp => self.scroll(-1),
            _ => {}
        }
    }

    fn scroll(&mut self, by: isize) {
        // The wheel moves like the arrows and never confirms.
        let code = if by > 0 { KeyCode::Down } else { KeyCode::Up };
        if self.composer.is_none() {
            self.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
    }

    pub fn follow(&mut self, intent: Intent) {
        // The second half of a double click must not answer what the first half asked.
        let asked = match self.overlays.last() {
            Some(Overlay::Stop { since, .. }) => Some(*since),
            _ => self.armed.as_ref().map(|a| a.since),
        };
        let answers = matches!(intent, Intent::Press(KeyCode::Enter | KeyCode::Char('y')));
        if answers && asked.is_some_and(|t| self.time - t < APART) {
            return;
        }
        // Text stays with the record it was written for, and a click never types.
        match &intent {
            Intent::Press(KeyCode::Char(_))
                if !matches!(self.overlays.last(), Some(Overlay::Palette(_))) =>
            {
                self.close_composer();
            }
            Intent::Press(_) | Intent::Nothing => {}
            _ => self.put_text_away(),
        }
        match intent {
            Intent::Go(view) => {
                self.overlays.clear();
                self.go(view);
            }
            Intent::Select(id) => ui::select(self, &id),
            Intent::Press(code) => self.handle_key(KeyEvent::new(code, KeyModifiers::NONE)),
            Intent::Open(id) => self.open(&id),
            Intent::Decide(key) => self.decide_on(&key),
            Intent::Arm(act) => {
                // A second click on the same control confirms. A double click is one click.
                match &self.armed {
                    Some(a) if a.act == *act => {
                        if self.time - a.since >= APART {
                            self.confirm();
                        }
                    }
                    _ => self.arm(*act),
                }
            }
            Intent::Nothing => {}
        }
    }

    /// Remembers when the owner looked, for the next "since you left".
    pub fn leave(&self) {
        if !self.demo && self.snap.initialized {
            let text = serde_json::json!({ "seen": self.snap.read_at }).to_string();
            let path = self.home.join(SEEN_FILE);
            let draft = self.home.join(format!(".{SEEN_FILE}.tmp"));
            if std::fs::write(&draft, text).is_ok() {
                let _ = std::fs::rename(&draft, path);
            }
        }
    }
}

const SEEN_FILE: &str = "tui-seen.json";

fn read_seen(home: &std::path::Path) -> Option<f64> {
    let text = std::fs::read_to_string(home.join(SEEN_FILE)).ok()?;
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()?
        .get("seen")?
        .as_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_that_is_not_known_is_never_called_not_done() {
        let home = std::env::temp_dir().join("hx-tui-no-such-home");
        let mut app = App::inline(home, false);
        let told = |app: &mut App, why: BenchError| {
            let read = Ok(Box::new(Snapshot::empty()));
            app.receive(Answer::Acted(Box::new(Act::Pause), Err(why.into()), read));
            app.note.take().expect("a message").text
        };
        let unknown = told(&mut app, BenchError::ResultUnknown("no answer".to_string()));
        assert!(unknown.starts_with("Not known yet"), "{unknown}");
        assert!(unknown.len() <= 70, "it has to fit 80 columns");
        let silent = told(
            &mut app,
            BenchError::SupervisorSilent("withdrawn".to_string()),
        );
        assert_eq!(silent, "Not done: withdrawn");
    }
}
