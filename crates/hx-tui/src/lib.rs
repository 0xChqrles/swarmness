//! Precision Mission Control Terminal UI (`hx tui` / `hx ui`).
//!
//! Built on `ratatui` + `crossterm` with:
//! - Obsidian dark mode palette & smooth 8-step sub-cell precision gauges
//! - Deterministic 30 FPS spring animations, heartbeats, Braille spinners & sliding toasts
//! - 6 Mission Control views (`Cockpit`, `Feed`, `Decisions`, `Strategist`, `Legs & Debrief`, `System`)
//! - Strict adherence to `swarmness` invariants: zero verdict edits, embargoes honored, blind A/B
//!   rating strips lineage/model labels, zero unattended live vendor calls, panic-safe terminal cleanup.

pub mod actions;
pub mod anim;
pub mod app;
pub mod data;
pub mod demo;
pub mod theme;
pub mod ui;

use std::io::{self, Stdout};
use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, Instant};

use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::actions::TuiResult;
use crate::app::App;
use crate::demo::DemoWorkspace;

/// Runtime configuration passed from `hx tui [--demo] [--refresh-ms N]`.
#[derive(Debug, Clone)]
pub struct TuiConfig {
    /// `$HX_HOME` directory (ignored when `demo == true`, which seeds a clean TempDir).
    pub home: PathBuf,
    /// Seed and launch a self-contained interactive demo workspace.
    pub demo: bool,
    /// Periodic ledger refresh cadence in milliseconds (default 2000ms).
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

/// Restores terminal raw mode, mouse capture, and alternate screen cleanly.
fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut out = io::stdout();
    let _ = execute!(out, LeaveAlternateScreen, DisableMouseCapture);
}

static PANIC_HOOK_ONCE: Once = Once::new();

/// Installs a panic hook (once per process) that always restores the user's terminal before
/// printing the panic.
fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            prev(info);
        }));
    });
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let init = (|| -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
            let mut stdout = io::stdout();
            execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
            let backend = CrosstermBackend::new(stdout);
            let mut terminal = Terminal::new(backend)?;
            terminal.clear()?;
            Ok(terminal)
        })();
        match init {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                restore_terminal();
                Err(err)
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture
        );
        let _ = self.terminal.show_cursor();
    }
}

/// Launches the interactive Precision Mission Control TUI.
pub fn run_tui(cfg: TuiConfig) -> TuiResult<()> {
    let _demo_guard: Option<DemoWorkspace>;
    let effective_home = if cfg.demo {
        let ws = DemoWorkspace::create()?;
        let path = ws.home.clone();
        _demo_guard = Some(ws);
        path
    } else {
        _demo_guard = None;
        cfg.home.clone()
    };

    install_panic_hook();
    let mut guard = TerminalGuard::enter()?;
    let mut app = App::new(effective_home, cfg.demo);

    let frame_dt = Duration::from_millis(33); // ~30 FPS
    let refresh_interval = Duration::from_millis(cfg.refresh_ms.max(250));
    let mut last_tick = Instant::now();
    let mut last_refresh = Instant::now();

    loop {
        guard.terminal.draw(|frame| ui::render(frame, &mut app))?;

        let elapsed = last_tick.elapsed();
        let poll_timeout = frame_dt.saturating_sub(elapsed);

        if event::poll(poll_timeout)? {
            match event::read()? {
                Event::Key(key)
                    if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    app.handle_key(key);
                }
                Event::Key(_) => {}
                Event::Mouse(mouse) => app.handle_mouse(mouse),
                Event::Resize(_, _) => {}
                _ => {}
            }
        }

        if app.should_quit {
            break;
        }

        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f64();
        if dt >= 0.016 {
            app.tick(dt);
            last_tick = now;
        }

        if now.duration_since(last_refresh) >= refresh_interval {
            if matches!(app.input_mode, app::InputMode::Normal) {
                app.refresh();
            }
            last_refresh = now;
        }
    }

    Ok(())
}
