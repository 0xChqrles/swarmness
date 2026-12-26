//! Effects applied to a finished frame. They move ink that is already there and never add a fact.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use crate::text::{is_clean, width};
use crate::theme::{self, mix, rgb};
use crate::viz::canvas::dither;

/// How many colours the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Depth {
    #[default]
    True,
    Indexed,
    Basic,
    None,
}

impl Depth {
    /// From the usual variables: `NO_COLOR`, `COLORTERM`, `TERM`.
    pub fn detect(var: impl Fn(&str) -> Option<String>) -> Self {
        let has = |k: &str| var(k).filter(|v| !v.is_empty());
        if has("NO_COLOR").is_some() {
            return Self::None;
        }
        let color = has("COLORTERM").unwrap_or_default();
        let term = has("TERM").unwrap_or_default();
        if color.contains("truecolor") || color.contains("24bit") || term.contains("direct") {
            Self::True
        } else if term.contains("256") || term.contains("kitty") || term.contains("ghostty") {
            Self::Indexed
        } else if term == "dumb" {
            Self::None
        } else {
            Self::Basic
        }
    }
}

/// Shows the new frame through the old one, dot pattern first, sweeping from the left.
pub fn dissolve(buf: &mut Buffer, before: &Buffer, area: Rect, progress: f64) {
    if progress >= 1.0 || before.area != buf.area {
        return;
    }
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let sweep = f64::from(x - area.x) / f64::from(area.width.max(1));
            let local = (progress * 1.9 - sweep * 0.9).clamp(0.0, 1.0);
            if local < dither(i32::from(x), i32::from(y)) {
                buf[(x, y)] = before[(x, y)].clone();
            }
        }
    }
}

/// Pushes everything toward the background, so what is drawn next stands in front.
pub fn dim(buf: &mut Buffer, amount: f64) {
    for cell in &mut buf.content {
        cell.fg = mix(rgb_or(cell.fg, theme::INK), theme::BG, amount);
        cell.bg = mix(rgb_or(cell.bg, theme::BG), theme::BG, amount);
        cell.modifier.remove(Modifier::BOLD);
    }
}

fn rgb_or(c: Color, fallback: Color) -> Color {
    if matches!(c, Color::Rgb(..)) {
        c
    } else {
        fallback
    }
}

/// A ring that opens from a point and fades. `t` runs from 0 to 1.
pub fn ping(buf: &mut Buffer, area: Rect, center: (f64, f64), t: f64, ink: Color) {
    if !(0.0..1.0).contains(&t) {
        return;
    }
    let area = area.intersection(buf.area);
    let reach = 4.0 + 46.0 * (1.0 - (1.0 - t).powi(3));
    let band = 1.2 + 5.0 * t;
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            // Cells are twice as high as they are wide.
            let (dx, dy) = (f64::from(x) - center.0, (f64::from(y) - center.1) * 2.0);
            let off = (dx.hypot(dy) - reach).abs();
            if off < band {
                let strength = (1.0 - off / band) * (1.0 - t);
                let cell = &mut buf[(x, y)];
                if cell.symbol() == " " {
                    if strength > 0.45 && dither(i32::from(x), i32::from(y)) < strength {
                        cell.set_symbol("·").set_fg(ink);
                    }
                } else {
                    cell.set_fg(mix(rgb_or(cell.fg, theme::INK), ink, strength));
                }
            }
        }
    }
}

/// Last stop before the terminal: no escape can leave, and colours fit what it can show.
pub fn finish(buf: &mut Buffer, depth: Depth) {
    // Half of a wide character that something was drawn over: the terminal would show it whole.
    let w = usize::from(buf.area.width);
    for i in 0..buf.content.len() {
        let last = (i + 1) % w == 0;
        if width(buf.content[i].symbol()) == 2 && (last || buf.content[i + 1].symbol() != " ") {
            buf.content[i].set_symbol(" ");
        }
    }
    for cell in &mut buf.content {
        if !is_clean(cell.symbol()) {
            cell.set_symbol(" ");
        }
        match depth {
            Depth::True => {}
            Depth::Indexed => {
                cell.fg = indexed(cell.fg);
                cell.bg = indexed(cell.bg);
            }
            Depth::Basic | Depth::None => {
                let ink = rgb_or(cell.fg, theme::INK);
                let bg = theme::luma(rgb_or(cell.bg, theme::BG));
                // What is filled or lifted keeps standing out: the selection must always show.
                let raised = bg > 14.0;
                cell.fg = if depth == Depth::None {
                    Color::Reset
                } else {
                    basic(ink)
                };
                cell.bg = Color::Reset;
                if raised {
                    cell.modifier.insert(Modifier::REVERSED);
                } else if theme::luma(ink) < 90.0 {
                    cell.modifier.insert(Modifier::DIM);
                }
            }
        }
    }
}

fn indexed(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    let (lo, hi) = (r.min(g).min(b), r.max(g).max(b));
    if hi - lo < 10 {
        return match lo {
            0..=11 => Color::Indexed(232),
            239..=255 => Color::Indexed(231),
            v => Color::Indexed(232 + ((v - 8) / 10).min(23)),
        };
    }
    let step = |v: u8| -> u8 {
        match v {
            0..=47 => 0,
            48..=114 => 1,
            _ => (v - 35) / 40,
        }
    };
    Color::Indexed(16 + 36 * step(r) + 6 * step(g) + step(b))
}

fn basic(c: Color) -> Color {
    // Its yellow cannot be read where the terminal is light.
    if c == theme::GAIN {
        return Color::Green;
    }
    let (r, g, b) = rgb(c);
    let (lo, hi) = (r.min(g).min(b), r.max(g).max(b));
    if hi - lo < 40 {
        // The background is the terminal's own here and may be light: never name white.
        return if hi > 100 {
            Color::Reset
        } else {
            Color::DarkGray
        };
    }
    let on = |v: u8| u16::from(v) * 10 > u16::from(hi) * 6;
    match (on(r), on(g), on(b)) {
        (true, true, _) => Color::Yellow,
        (true, _, true) => Color::Magenta,
        (true, ..) => Color::Red,
        (_, true, true) => Color::Cyan,
        (_, true, _) => Color::Green,
        _ => Color::Blue,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_follows_the_environment() {
        let env = |pairs: &'static [(&str, &str)]| {
            Depth::detect(move |k| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_string())
            })
        };
        assert_eq!(env(&[("COLORTERM", "truecolor")]), Depth::True);
        assert_eq!(env(&[("TERM", "xterm-256color")]), Depth::Indexed);
        assert_eq!(
            env(&[("COLORTERM", "truecolor"), ("NO_COLOR", "1")]),
            Depth::None
        );
        assert_eq!(env(&[("TERM", "linux")]), Depth::Basic);
    }

    #[test]
    fn nothing_dangerous_leaves_the_buffer() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 1));
        buf[(0, 0)].set_symbol("\x1b");
        buf[(1, 0)].set_symbol("a").set_fg(theme::SIGNAL);
        finish(&mut buf, Depth::Indexed);
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert!(matches!(buf[(1, 0)].fg, Color::Indexed(_)));
    }

    #[test]
    fn effects_stay_inside_any_area() {
        for (w, h) in [(0, 0), (1, 1), (2, 2), (9, 4)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            let before = buf.clone();
            ping(&mut buf, area, (3.0, 1.0), 0.3, theme::SURPRISE);
            dissolve(&mut buf, &before, area, 0.5);
            dim(&mut buf, 0.6);
        }
    }
}
