//! The owner's screen (`hx tui`, `hx ui`).
//!
//! It shows the problem as a range of hills whose heights were measured, what the swarm has won
//! of them, and what waits for the owner. It reads the ledger and never writes to it: a decision
//! goes to the supervisor, or takes its lock when it is not running.
//!
//! Layers, from the ledger up: [`data`] and [`landscape`] read, [`app`] decides what keys do,
//! [`ui`] draws with [`kit`] and [`viz`], [`fx`] has the last word on every frame.

pub mod actions;
pub mod alpha;
pub mod app;
pub mod composer;
pub mod data;
pub mod demo;
mod demo_history;
pub mod fx;
pub mod kit;
pub mod landscape;
pub mod text;
pub mod theme;
pub mod ui;
pub mod viz;

use std::io::{self, IsTerminal, Stdout, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, EnterAlternateScreen,
    LeaveAlternateScreen, SetTitle,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use rustix::event::{poll, PollFd, PollFlags};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGTSTP};
use signal_hook::iterator::Signals;

use crate::actions::{TuiError, TuiResult};
use crate::app::{App, Tone};
use crate::demo::DemoWorkspace;
use crate::fx::Depth;

/// Runtime configuration passed from `hx tui [--demo] [--refresh-ms N]`.
#[derive(Debug, Clone)]
pub struct TuiConfig {
    /// `$HX_HOME` (ignored when `demo` is set, which seeds a throwaway one).
    pub home: PathBuf,
    /// Seed and open a self-contained demo.
    pub demo: bool,
    /// How often the ledger is checked for changes, in milliseconds.
    pub refresh_ms: u64,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            home: PathBuf::from(".hx"),
            demo: false,
            refresh_ms: 2000,
        }
    }
}

type Screen = Terminal<CrosstermBackend<Stdout>>;

/// Set while the screen is ours, so giving it back twice does nothing.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// Gives the terminal back as it was found.
fn restore_terminal() {
    if !TAKEN.swap(false, Ordering::SeqCst) {
        return;
    }
    if tells_keys_apart() {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableFocusChange,
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = disable_raw_mode();
}

fn take_terminal(mouse: bool) -> io::Result<()> {
    TAKEN.store(true, Ordering::SeqCst);
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange,
        SetTitle("swarmness")
    )?;
    if tells_keys_apart() {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        execute!(out, PushKeyboardEnhancementFlags(flags))?;
    }
    if mouse {
        execute!(out, EnableMouseCapture)?;
    }
    Ok(())
}

/// Whether the terminal can say that Shift was held with Enter. It is asked once, in raw mode.
pub(crate) fn tells_keys_apart() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| supports_keyboard_enhancement().unwrap_or(false))
}

fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // A worker that fails is reported in the footer and must not take the screen away.
            if std::thread::current().name() == Some("main") {
                restore_terminal();
                previous(info);
            }
        }));
    });
}

/// How long an act under way may hold up an end that was asked for from outside.
const LAST_WORDS: Duration = Duration::from_secs(3);

/// Whether the process was asked to end, and what it must delete if it cannot end by itself.
#[derive(Clone, Default)]
pub(crate) struct Ending {
    pub(crate) asked: Arc<AtomicBool>,
    scrap: Arc<Mutex<Option<PathBuf>>>,
}

impl Ending {
    /// Watches from another thread for a signal and for a terminal that is gone. Reading a
    /// terminal that was closed never returns, so the loop cannot be trusted to end by itself.
    pub(crate) fn watch(&self, signals: &[i32]) -> io::Result<()> {
        let mut signals = Signals::new(signals)?;
        let ending = self.clone();
        std::thread::spawn(move || loop {
            let gone = is_hung_up();
            if gone || signals.pending().next().is_some() {
                ending.asked.store(true, Ordering::Relaxed);
                std::thread::sleep(LAST_WORDS + Duration::from_secs(1));
                // The loop holds the output for ever when it writes to a terminal that nobody reads.
                std::thread::spawn(restore_terminal);
                std::thread::sleep(Duration::from_millis(200));
                if let Some(dir) = ending.scrap.lock().ok().and_then(|mut s| s.take()) {
                    let _ = std::fs::remove_dir_all(dir);
                }
                std::process::exit(1);
            }
            std::thread::sleep(Duration::from_millis(200));
        });
        Ok(())
    }
}

/// Whether the input is no terminal any more, or one whose other end is closed.
fn is_hung_up() -> bool {
    let input = io::stdin();
    !input.is_terminal() || is_closed(&input)
}

/// Whether the other end of a terminal is closed. It still counts as a terminal then. macOS
/// answers only when it is asked for this by name.
fn is_closed(terminal: &impl AsFd) -> bool {
    let mut asked = [PollFd::new(terminal, PollFlags::HUP)];
    poll(&mut asked, 0).is_ok_and(|n| n > 0) && asked[0].revents().contains(PollFlags::HUP)
}

pub(crate) struct Guard {
    pub(crate) screen: Screen,
    mouse: bool,
}

impl Guard {
    pub(crate) fn enter() -> io::Result<Self> {
        let start = || -> io::Result<Screen> {
            take_terminal(true)?;
            let mut screen = Terminal::new(CrosstermBackend::new(io::stdout()))?;
            screen.clear()?;
            Ok(screen)
        };
        match start() {
            Ok(screen) => Ok(Self {
                screen,
                mouse: true,
            }),
            Err(e) => {
                restore_terminal();
                Err(e)
            }
        }
    }

    /// Ctrl+Z: gives the terminal to the shell until it lets us go on.
    pub(crate) fn suspend(&mut self) -> io::Result<()> {
        self.lend(|| {
            let _ = signal_hook::low_level::raise(SIGTSTP);
        })
    }

    /// Gives the terminal to `f`, such as the login of another tool, and takes it back.
    pub(crate) fn lend<T>(&mut self, f: impl FnOnce() -> T) -> io::Result<T> {
        restore_terminal();
        let answer = f();
        take_terminal(self.mouse)?;
        self.screen.clear()?;
        Ok(answer)
    }

    fn toggle_mouse(&mut self) -> io::Result<bool> {
        self.mouse = !self.mouse;
        if self.mouse {
            execute!(io::stdout(), EnableMouseCapture)?;
        } else {
            execute!(io::stdout(), DisableMouseCapture)?;
        }
        Ok(self.mouse)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Opens the screen and stays until the owner leaves or the process is asked to end.
pub fn run_tui(cfg: TuiConfig) -> TuiResult<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(TuiError::Message(
            "this screen needs a terminal; `hx status` and `hx feed` print without one".to_string(),
        ));
    }
    let ending = Ending::default();
    ending.watch(&[SIGTERM, SIGHUP, SIGINT])?;
    install_panic_hook();
    crossterm::style::force_color_output(true);
    let every = Duration::from_millis(cfg.refresh_ms.max(250));
    if cfg.demo {
        println!("Preparing the demo");
        let demo = prepare_demo(&ending)?;
        let app = App::open_home(demo.home.clone(), true);
        session(&mut Guard::enter()?, app, every, &ending)
    } else {
        let app = App::open_home(cfg.home, false);
        session(&mut Guard::enter()?, app, every, &ending)
    }
}

/// A home of its own for the demo, deleted on leaving.
fn prepare_demo(ending: &Ending) -> TuiResult<DemoWorkspace> {
    let demo = DemoWorkspace::fresh()?;
    if let Ok(mut scrap) = ending.scrap.lock() {
        *scrap = Some(demo.home.clone());
    }
    Ok(demo)
}

fn session(guard: &mut Guard, mut app: App, every: Duration, ending: &Ending) -> TuiResult<()> {
    app.depth = Depth::detect(|k| std::env::var(k).ok());
    app.motion = std::env::var("HX_TUI_MOTION").map_or(true, |v| v != "off")
        && matches!(app.depth, Depth::True | Depth::Indexed);

    let (mut ticked, mut checked, mut drawn) = (Instant::now(), Instant::now(), Instant::now());
    let mut asked: Option<Instant> = None;
    let mut focused = true;
    let mut dirty = true;
    while !app.quit && asked.is_none_or(|t| t.elapsed() < LAST_WORDS) {
        if asked.is_none() && ending.asked.load(Ordering::Relaxed) {
            asked = Some(Instant::now());
            app.leave_when_done();
        }
        let rate = if focused { app.frame_rate() } else { 1.0 };
        let frame = Duration::from_secs_f64(1.0 / rate);
        if dirty || drawn.elapsed() >= frame {
            let now = Instant::now();
            app.tick(now.duration_since(ticked).as_secs_f64());
            ticked = now;
            guard.screen.draw(|f| ui::render(f, &mut app))?;
            drawn = Instant::now();
            dirty = false;
        }
        if event::poll(
            frame
                .saturating_sub(drawn.elapsed())
                .min(Duration::from_millis(250)),
        )? {
            // Take in all that is waiting before drawing once.
            loop {
                match event::read()? {
                    Event::Key(key) if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        match key.code {
                            KeyCode::Char('z') => {
                                app.disarm();
                                guard.suspend()?;
                                app.refresh();
                            }
                            KeyCode::Char('l') => guard.screen.clear()?,
                            _ => app.handle_key(key),
                        }
                    }
                    Event::Key(key)
                        if key.code == KeyCode::Char('M')
                            && app.composer.is_none()
                            && app.overlays.is_empty() =>
                    {
                        let words = if guard.toggle_mouse()? {
                            "Mouse on"
                        } else {
                            "Mouse off: drag to select text"
                        };
                        app.disarm();
                        app.say(Tone::Plain, words);
                    }
                    Event::Key(key) => app.handle_key(key),
                    Event::Paste(text) => app.paste(&text),
                    Event::Mouse(mouse) => app.handle_mouse(mouse),
                    Event::FocusGained => focused = true,
                    Event::FocusLost => {
                        // An Enter meant for another moment must confirm nothing.
                        app.disarm();
                        focused = false;
                    }
                    Event::Resize(..) => {}
                }
                dirty = true;
                if app.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        if let Some(text) = app.copy.take() {
            copy_to_clipboard(&text)?;
        }
        if std::mem::take(&mut app.demo_wanted) {
            app.say(Tone::Plain, "Preparing the demo");
            guard.screen.draw(|f| ui::render(f, &mut app))?;
            let demo = prepare_demo(ending)?;
            session(
                guard,
                App::open_home(demo.home.clone(), true),
                every,
                ending,
            )?;
            app.note = None;
            app.refresh();
            (ticked, dirty) = (Instant::now(), true);
        }
        if checked.elapsed() >= every {
            app.refresh_if_changed();
            checked = Instant::now();
        }
    }
    app.leave();
    Ok(())
}

/// OSC 52: the terminal puts the text on the clipboard, over ssh too.
fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let mut out = io::stdout();
    write!(
        out,
        "\x1b]52;c;{}\x07",
        base64(text::clean(text).as_bytes())
    )?;
    out.flush()
}

fn base64(bytes: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(SET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use rustix::fs::{open, Mode, OFlags};
    use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};

    #[test]
    fn a_terminal_whose_window_is_gone_is_noticed() {
        let window = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("pty");
        grantpt(&window).expect("grant");
        unlockpt(&window).expect("unlock");
        let name = ptsname(&window, Vec::new()).expect("name");
        let flags = OFlags::RDWR | OFlags::NOCTTY;
        let terminal = open(name.as_c_str(), flags, Mode::empty()).expect("terminal");
        assert!(!super::is_closed(&terminal), "the window is open");
        drop(window);
        assert!(super::is_closed(&terminal), "the window is gone");
    }

    #[test]
    fn base64_pads_like_everyone_else() {
        for (text, code) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("v2", "djI="),
        ] {
            assert_eq!(super::base64(text.as_bytes()), code);
        }
    }
}
