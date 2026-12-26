//! The first thing anyone sees: no ledger at this path, and the ways to begin.
//!
//! Nothing here writes. The range takes over by itself once a goal has been recorded.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::app::{App, Intent, Tone};
use crate::kit::{bold, column, hint, ink, inset, level, line, paragraph, row};
use crate::text::{width, wrap};
use crate::theme;
use crate::viz::canvas::Canvas;
use crate::viz::digits;
use crate::viz::terrain::{self, Scene};

/// Any goal, in the owner's own words.
pub(super) const NEW_GOAL: &str = "hx goal new goal.toml";
/// The goal of a pack: raise its score.
const PACK_GOAL: &str = "hx goal new --from-pack";
const NAME: &str = "swarmness";
const WHAT: &str =
    "Coding agents work toward a goal that you state. A program that none of them can \
                    touch checks whether each step is real.";

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('d') => app.demo_wanted = true,
        KeyCode::Char('y') => {
            app.say(
                Tone::Plain,
                "Copied. Write what you want in goal.toml, then run it",
            );
            app.copy = Some(NEW_GOAL.to_string());
        }
        KeyCode::Char('p') => {
            app.say(Tone::Plain, "Copied. Run it in a shell, beside your pack");
            app.copy = Some(PACK_GOAL.to_string());
        }
        _ => return false,
    }
    true
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    let room = inset(area, 1);
    let page = column(room, room.width.saturating_sub(64) / 2, 64);
    let air = u16::from(area.height >= 16);
    let name = if area.width >= 60 && air > 0 { 4 } else { 1 };
    let what = wrap(WHAT, page.width as usize).len() as u16;
    let high = name + what + 3 + 3 * air;
    let block = level(page, (area.height - 1 - high) / 3, high);

    if name == 1 {
        line(buf, block, 0, NAME, bold(theme::INK));
    } else {
        digits::large(buf, block.x, block.y, NAME, theme::INK);
    }
    let mut y = name + air;
    y += paragraph(buf, block, y, 0, WHAT, ink(theme::INK)) as u16 + air;
    for (key, does, command) in [
        ('d', "see a demo", "hx tui --demo"),
        ('y', "set a goal", NEW_GOAL),
        ('p', "from a pack", PACK_GOAL),
    ] {
        let at = row(block, y);
        let lit = app.hovers(at);
        let tone = if lit { theme::INK } else { theme::MUTE };
        line(buf, at, 0, &key.to_string(), bold(theme::INK));
        line(buf, column(at, 3, 13), 0, does, ink(tone));
        line(
            buf,
            column(at, 17.min(at.width - 23), at.width),
            0,
            command,
            ink(theme::FAINT),
        );
        app.hit(at, Intent::Press(KeyCode::Char(key)));
        y += 1;
    }

    sea(
        app,
        buf,
        level(
            area,
            block.bottom() - area.y,
            area.height - block.bottom() - 1,
        ),
    );
    foot(app, buf, row(inset(area, 1), area.height - 1));
}

/// Fills `area` with the sea, from its horizon down.
fn sea(app: &App, buf: &mut Buffer, area: Rect) {
    let mut c = Canvas::new(area.width, area.height * 2);
    let scene = Scene {
        hills: &[],
        scale: 1.0,
        noise: 0.05,
        time: app.ambient * 0.6,
        selected: None,
    };
    terrain::draw(&mut c, &scene, &[]);
    let all = Rect::new(0, 0, area.width, area.height * 2);
    let mut whole = Buffer::empty(all);
    c.blit(&mut whole, all);
    for (x, y) in area.positions().map(|p| (p.x, p.y)) {
        let from = &whole[(x - area.x, y - area.y + area.height)];
        buf[(x, y)].set_symbol(from.symbol()).set_fg(from.fg);
    }
}

/// What just happened, or where there is no ledger.
fn foot(app: &mut App, buf: &mut Buffer, area: Rect) {
    if let Some(note) = &app.note {
        return super::say(buf, area, note);
    }
    let help = column(area, area.width - 10, 10);
    hint(buf, help, 0, "?", "all keys", theme::MUTE);
    app.hit(help, Intent::Press(KeyCode::Char('?')));
    let label = "No ledger yet at ";
    let path = app.home.join("ledger").display().to_string();
    let used = line(buf, area, 0, label, ink(theme::FAINT));
    let room = column(area, used, area.width - used - 13);
    // The end of a path says more than its beginning.
    let fits = |t: &&str| width(t) < room.width as usize;
    let tail = path.char_indices().map(|(i, _)| &path[i..]).find(fits);
    let tail = tail.unwrap_or_default();
    let cut = if tail == path { "" } else { "…" };
    line(buf, room, 0, &format!("{cut}{tail}"), ink(theme::FAINT));
}
