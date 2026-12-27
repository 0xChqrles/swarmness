//! Taking the terminal, and giving it back as it was found, whatever happens.

use std::io::{self, IsTerminal, Stdout, Write};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, EnterAlternateScreen,
    LeaveAlternateScreen, SetTitle,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use rustix::event::{poll, PollFd, PollFlags};
use signal_hook::consts::SIGTSTP;
use signal_hook::iterator::Signals;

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

fn take_terminal() -> io::Result<()> {
    TAKEN.store(true, Ordering::SeqCst);
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange,
        EnableMouseCapture,
        SetTitle("swarmness")
    )?;
    if tells_keys_apart() {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        execute!(out, PushKeyboardEnhancementFlags(flags))?;
    }
    Ok(())
}

/// Whether the terminal can say that Shift was held with Enter. It is asked once, in raw mode.
pub(crate) fn tells_keys_apart() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| supports_keyboard_enhancement().unwrap_or(false))
}

pub(crate) fn install_panic_hook() {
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

/// Whether the process was asked to end.
#[derive(Clone, Default)]
pub(crate) struct Ending {
    pub(crate) asked: Arc<AtomicBool>,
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

/// Asks the terminal to put words to where the owner pastes from (OSC 52). Not every terminal does,
/// and none says so.
pub(crate) fn copy_by_terminal(words: &str) -> io::Result<()> {
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{}\x07", base64(words.as_bytes()))?;
    out.flush()
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for part in bytes.chunks(3) {
        let byte = |n: usize| u32::from(part.get(n).copied().unwrap_or(0));
        let all = byte(0) << 16 | byte(1) << 8 | byte(2);
        for n in 0..4 {
            text.push(match n <= part.len() {
                true => char::from(SIGNS[(all >> (18 - 6 * n)) as usize & 63]),
                false => '=',
            });
        }
    }
    text
}

pub(crate) struct Guard {
    pub(crate) screen: Screen,
}

impl Guard {
    pub(crate) fn enter() -> io::Result<Self> {
        let start = || -> io::Result<Screen> {
            take_terminal()?;
            let mut screen = Terminal::new(CrosstermBackend::new(io::stdout()))?;
            screen.clear()?;
            Ok(screen)
        };
        match start() {
            Ok(screen) => Ok(Self { screen }),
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
        take_terminal()?;
        self.screen.clear()?;
        Ok(answer)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

#[cfg(test)]
mod tests {
    use rustix::fs::{open, Mode, OFlags};
    use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};

    #[test]
    fn words_go_to_the_terminal_as_base64() {
        let given = ["", "a", "ab", "abc", "été\n"].map(|w| super::base64(w.as_bytes()));
        assert_eq!(given, ["", "YQ==", "YWI=", "YWJj", "w6l0w6kK"]);
    }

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
}
