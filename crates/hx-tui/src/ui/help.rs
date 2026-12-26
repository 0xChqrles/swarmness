//! The keys of the screen in front, the messages of the session, and the question that stands
//! before everything is stopped.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::record::{buttons, front, inside, own_key, show, Sheet};
use super::Hint;
use crate::app::{App, Intent, Overlay, Tone, View};
use crate::kit::{bold, column, ink, line, paragraph, row, Scroll};
use crate::text::{ago, count, span, width, wrap};
use crate::theme;

fn scroll_of(app: &mut App) -> Option<&mut Scroll> {
    match app.overlays.last_mut() {
        Some(Overlay::Help(s) | Overlay::Log(s)) => Some(s),
        _ => None,
    }
}

pub fn key(app: &mut App, key: KeyEvent) {
    let by = match key.code {
        KeyCode::Esc | KeyCode::Char('?' | 'q' | '!') => {
            app.overlays.pop();
            return;
        }
        KeyCode::Char('S') if app.snap.initialized => return app.ask_to_stop(),
        KeyCode::Down | KeyCode::Char('j') => 1,
        KeyCode::Up | KeyCode::Char('k') => -1,
        KeyCode::PageDown | KeyCode::Char(' ') => 10,
        KeyCode::PageUp => -10,
        KeyCode::Home => isize::MIN,
        KeyCode::End => isize::MAX,
        _ => return,
    };
    if let Some(s) = scroll_of(app) {
        s.by(by);
    }
}

fn scrolled(app: &mut App, buf: &mut Buffer, area: Rect, sheet: &Sheet) {
    let mut scroll = scroll_of(app).copied().unwrap_or_default();
    let (_, foot) = show(app, buf, area, sheet, 2, &mut scroll);
    let mut keys = vec![("esc", "close", KeyCode::Esc)];
    if scroll.max > 0 {
        keys.push(("↑↓", "more", KeyCode::Down));
    }
    buttons(app, buf, foot, 1, &keys);
    if let Some(s) = scroll_of(app) {
        *s = scroll;
    }
}

// ------------------------------------------------------------------ help

fn view_keys(view: View) -> &'static [Hint] {
    match view {
        View::Range => &[
            ("←→ ↑↓", "choose a pool"),
            ("⏎", "open it"),
            ("space", "replay"),
            (", .", "one step in the replay"),
            ("height", "the most a pool could give"),
            ("colour", "what is won there"),
        ],
        View::Feed => &[
            ("↑↓", "choose"),
            ("⏎", "open"),
            ("/", "search"),
            ("f", "everything, or results"),
        ],
        View::Decide => &[
            ("↑↓", "choose"),
            ("a", "accept or approve"),
            ("x", "decline, or take back"),
            ("⏎", "its page"),
            ("←→", "the text you prefer"),
            ("c", "copy command or hash"),
        ],
        View::Strategist => &[
            ("i", "write to it"),
            ("←→", "its sources"),
            ("⏎", "open one"),
            ("n", "its notebook"),
            ("f", "all the facts"),
            ("d", "decide"),
        ],
        View::Legs => &[
            ("↑↓", "choose"),
            ("⏎", "open"),
            ("←→", "on its page: work, brief, debrief"),
            ("i", "on its page: talk with it"),
            ("p", "on its page: put it first"),
        ],
        View::System => &[
            ("↑↓", "choose"),
            ("⏎", "open or do"),
            ("←→", "change a number"),
        ],
    }
}

const PAGE_KEYS: [Hint; 6] = [
    ("↑↓ ⏎", "open what it names"),
    ("m", "more, or less"),
    ("y", "copy its id"),
    ("esc", "back one"),
    ("q", "close"),
    ("S", "stop everything"),
];

const WELCOME_KEYS: [Hint; 2] = [("d", "open the demo"), ("y", "copy the first command")];

const EVERYWHERE: [Hint; 9] = [
    ("1-6 tab", "go to a screen"),
    ("d", "decide"),
    (":", "find or do"),
    ("S", "stop everything"),
    ("!", "messages"),
    ("y", "copy the id"),
    ("r", "read the ledger again"),
    ("M", "mouse on, off"),
    ("q", "leave"),
];

const WORDS: [Hint; 5] = [
    ("pool", "a place where gain could be"),
    ("leg", "one session of a coding agent"),
    ("plan", "a subscription that legs use"),
    ("sealed", "hidden until the judge rules"),
    ("surprise", "a result nobody expected"),
];

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let on_page = app.overlays.iter().any(|o| matches!(o, Overlay::Record(_)));
    let fresh = !app.snap.initialized;
    let (title, own): (_, Vec<Hint>) = if on_page {
        let act = own_key(app).map(|(key, label, _)| (key, label));
        ("Page", act.into_iter().chain(PAGE_KEYS).collect())
    } else if fresh {
        ("First steps", WELCOME_KEYS.to_vec())
    } else {
        let mut keys = view_keys(app.view).to_vec();
        if app.view == View::Range && super::goal::is_shown(app) {
            keys = vec![("↑↓", "choose"), ("⏎", "open it")];
        }
        // Only the stand-ins of the demo can answer.
        keys.retain(|(key, _)| app.demo || *key != "i");
        (app.view.label(), keys)
    };
    let mut everywhere = EVERYWHERE.to_vec();
    everywhere.retain(|(key, _)| !fresh || matches!(*key, ":" | "!" | "M" | "q"));
    if app.is_stopped() {
        let stop = everywhere.iter_mut().filter(|(key, _)| *key == "S");
        stop.for_each(|hint| hint.1 = "clear the stop");
    }
    if on_page {
        everywhere.clear();
    }
    let mut sheet = Sheet::new(title, "", inside(area), 60);
    for (heading, list) in [
        ("", own),
        ("Everywhere", everywhere),
        ("Words", WORDS.to_vec()),
    ] {
        if list.is_empty() {
            continue;
        }
        if !heading.is_empty() {
            sheet.gap();
            sheet.text(0, heading, ink(theme::FAINT), 1);
        }
        let tone = if heading == "Words" {
            ink(theme::MUTE)
        } else {
            bold(theme::INK)
        };
        for (key, words) in list {
            sheet.pair((key, tone), 11, words, 9);
        }
    }
    scrolled(app, buf, area, &sheet);
}

// -------------------------------------------------------------- messages

pub fn draw_log(app: &mut App, buf: &mut Buffer, area: Rect) {
    let w = inside(area);
    let lines = app
        .log
        .iter()
        .map(|n| wrap(&n.text, 12).len())
        .sum::<usize>();
    let mut sheet = Sheet::new("Messages", "", w, lines + 4);
    if app.log.is_empty() {
        sheet.text(0, "Nothing was said yet.", ink(theme::MUTE), 1);
    }
    // The newest first: it is the one that made the owner look.
    for note in app.log.iter().rev() {
        let failed = if note.tone == Tone::Fail { "× " } else { "" };
        let since = ago(app.now() - note.at);
        sheet.pair(
            (&since, ink(theme::FAINT)),
            13,
            &format!("{failed}{}", note.text),
            usize::MAX,
        );
    }
    scrolled(app, buf, area, &sheet);
}

// ------------------------------------------------------------------ stop

/// What will follow, in three lines at most, the most important first.
fn follows(app: &App, clear: bool) -> Vec<String> {
    let Some(controls) = app.snap.status.as_ref().map(|s| &s.controls) else {
        return Vec::new();
    };
    if clear {
        let lease = match controls.lease_remaining_secs.filter(|s| *s > 0) {
            _ if !controls.supervisor_running => {
                "The harness is not running, so nothing starts yet.".to_string()
            }
            Some(s) => format!(
                "New legs may start at once: the lease runs for {} more.",
                span(s as f64)
            ),
            None => "No leg starts before you give a lease.".to_string(),
        };
        let held = match (controls.paused, controls.draining) {
            (true, true) => "The pause and the drain end with it.",
            (true, false) => "The pause you set ends with it.",
            (false, true) => "The drain you asked for ends with it.",
            (false, false) => "Legs that were ended do not come back.",
        };
        return vec![held.to_string(), lease];
    }
    let nothing = "Nothing starts until you clear it: no leg, job or release.".to_string();
    if !controls.supervisor_running {
        let down = "The harness is not running. The stop will hold when it starts.";
        return vec![down.to_string(), nothing];
    }
    let legs = match app.snap.working() {
        0 => "No leg is at work now.".to_string(),
        1 => "1 leg ends within 30 seconds, its work is saved.".to_string(),
        n => format!(
            "{} end within 30 seconds, their work is saved.",
            count(n, "leg")
        ),
    };
    let job = "A running job is cancelled, the queue is kept.".to_string();
    vec![legs, job, nothing]
}

pub fn draw_stop(app: &mut App, buf: &mut Buffer, area: Rect, clear: bool) {
    let (question, yes, no, tint) = if clear {
        ("Clear the stop?", "clear it", "stay stopped", theme::INK)
    } else {
        (
            "Stop everything?",
            "stop everything",
            "leave it",
            theme::STOP,
        )
    };
    let list = follows(app, clear).join("\n");
    let lines = wrap(&list, inside(area) as usize).len() as u16;
    let gap = u16::from(area.height >= 16);
    let room = front(app, buf, area, 2 + lines + 2 * gap, "", "");
    line(buf, room, 0, question, bold(tint));
    paragraph(buf, room, 1 + gap, 0, &list, ink(theme::INK));

    let answers = row(room, room.height - 1);
    let yes = format!(" y {yes} ");
    let yes_at = column(answers, 0, width(&yes) as u16);
    let style = if app.hovers(yes_at) {
        bold(theme::BG).bg(tint)
    } else {
        bold(tint).bg(theme::LIFT)
    };
    line(buf, yes_at, 0, &yes, style);
    app.hit(yes_at, Intent::Press(KeyCode::Char('y')));
    let no_at = column(answers, yes_at.width + 2, answers.width);
    buttons(app, buf, no_at, 0, &[("esc", no, KeyCode::Esc)]);
}
