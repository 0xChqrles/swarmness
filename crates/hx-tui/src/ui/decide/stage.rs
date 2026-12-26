//! Two texts, and which one is better. Nothing tells where they come from.

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{control_height, controls, scroll_key, settled, Control};
use crate::actions::{Act, Pick};
use crate::app::{App, Intent};
use crate::kit::{column, ink, level, line, scrollbar, Scroll};
use crate::text::wrap;
use crate::theme;
use crate::ui::{headline, page};

/// Longest time one rating can claim. Someone who walks away is not rating, and the week's
/// minutes must not be spent by a screen left open.
const LONGEST_RATING: f64 = 300.0;

pub(super) fn key(app: &mut App, code: KeyCode) -> bool {
    let state = &mut app.decide;
    match code {
        KeyCode::Left => state.lean = Some(Pick::Left),
        KeyCode::Right => state.lean = Some(Pick::Right),
        // Down reads to the end first. The wheel sends the same key.
        KeyCode::Down if state.scroll.at < state.scroll.max => state.scroll.by(1),
        KeyCode::Down | KeyCode::Char('=') => state.lean = Some(Pick::Tie),
        KeyCode::Up if state.scroll.at > 0 => state.scroll.by(-1),
        KeyCode::Up => state.lean = None,
        KeyCode::Enter => choose(app),
        KeyCode::Esc => {
            state.stage = false;
            state.scroll = Scroll::default();
        }
        code => return scroll_key(state, code),
    }
    true
}

fn spent(app: &App) -> bool {
    let (used, budget) = app.snap.rating_minutes;
    used >= budget
}

fn choose(app: &mut App) {
    if !settled(app) || spent(app) {
        return;
    }
    let pair = app.snap.pairs.get(app.decide.pair.index()).cloned();
    if let (Some(pick), Some(pair), Some(since)) = (app.decide.lean, pair, app.decide.shown_at) {
        let seconds = (app.time - since).clamp(1.0, LONGEST_RATING).round() as u64;
        app.arm(Act::Rate {
            pair,
            pick,
            seconds,
        });
    }
}

pub(super) fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let Some(pair) = app.snap.pairs.get(app.decide.pair.index()).cloned() else {
        return;
    };
    let time = app.time;
    app.decide.shown_at.get_or_insert(time);
    let spent = spent(app);
    let question = if spent {
        "This week's minutes are given. The pairs keep."
    } else {
        "Which one is better?"
    };
    let foot = control_height(area);
    let room = headline(buf, page(area), question);
    let gap = 4;
    let w = (room.width - gap) / 2;
    let texts = [&pair.left, &pair.right].map(|t| wrap(t, w as usize));
    let longest = texts[0].len().max(texts[1].len());
    let words = level(room, 0, room.height.saturating_sub(foot + 1));
    let from = app.decide.scroll.fit(longest, words.height);
    app.decide.room = words.height;

    let lean = app.decide.lean;
    let sides = [(Pick::Left, KeyCode::Left), (Pick::Right, KeyCode::Right)];
    for (i, (lines, (pick, code))) in texts.iter().zip(sides).enumerate() {
        let at = column(words, i as u16 * (w + gap), w);
        let off = lean.is_some_and(|l| l != pick && l != Pick::Tie);
        let tone = if off { theme::FAINT } else { theme::INK };
        // They scroll together, and the shorter one stays at its end.
        let from = from.min(lines.len().saturating_sub(at.height as usize));
        for (y, text) in (0..at.height).zip(&lines[from..]) {
            line(buf, at, y, text, ink(tone));
        }
        app.hit(at, Intent::Press(code));
    }
    scrollbar(buf, words, from, longest);
    if spent {
        return;
    }
    let armed = app.is_armed(|a| matches!(a, Act::Rate { .. }));
    let picks = [
        (Pick::Left, "←", "Left", KeyCode::Left),
        (Pick::Tie, "=", "Tie", KeyCode::Char('=')),
        (Pick::Right, "→", "Right", KeyCode::Right),
    ];
    let list = picks.map(|(pick, key, word, code)| {
        let on = lean == Some(pick);
        Control {
            key: if on { "⏎" } else { key },
            word: word.to_string(),
            intent: Intent::Press(if on { KeyCode::Enter } else { code }),
            armed: on && armed,
            off: lean.is_some() && !on,
        }
    });
    let y = (longest as u16).min(words.height) + 1;
    controls(app, buf, level(room, y, foot), &list);
}
