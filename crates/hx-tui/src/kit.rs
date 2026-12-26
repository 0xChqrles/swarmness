//! The parts every screen is made of. They draw straight into the buffer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use hx_release::rule::{THRESHOLD_NEVER_BELOW, THRESHOLD_RELEASE_NOW};

use crate::composer::Composer;
use crate::text::{self, cut, width};
use crate::theme;

pub fn ink(c: Color) -> Style {
    Style::new().fg(c)
}

/// `area` cut to a column of `w` cells, `x` from its left edge.
pub fn column(area: Rect, x: u16, w: u16) -> Rect {
    let x = x.min(area.width);
    Rect {
        x: area.x + x,
        width: w.min(area.width - x),
        ..area
    }
}

/// `area` cut to `h` lines, `y` from its top.
pub fn level(area: Rect, y: u16, h: u16) -> Rect {
    let y = y.min(area.height);
    Rect {
        y: area.y + y,
        height: h.min(area.height - y),
        ..area
    }
}

pub fn row(area: Rect, y: u16) -> Rect {
    level(area, y, 1)
}

/// `area` without `by` cells on the left and on the right.
pub fn inset(area: Rect, by: u16) -> Rect {
    column(area, by, area.width.saturating_sub(2 * by))
}

/// A thin line along the first row of `area`.
pub fn hairline(buf: &mut Buffer, area: Rect) {
    let area = row(area, 0).intersection(buf.area);
    for x in area.x..area.right() {
        buf[(x, area.y)].set_symbol("─").set_fg(theme::HAIR);
    }
}

pub fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

/// Writes one line inside `area`, cut to its width, on row `row`. Returns the cells used.
pub fn line(buf: &mut Buffer, area: Rect, row: u16, text: &str, style: Style) -> u16 {
    spans(buf, area, row, &[(text, style)])
}

/// Same, with several styles after each other.
pub fn spans(buf: &mut Buffer, area: Rect, row: u16, parts: &[(&str, Style)]) -> u16 {
    let area = area.intersection(buf.area);
    if row >= area.height {
        return 0;
    }
    let mut used = 0;
    for (part, style) in parts {
        let left = area.width.saturating_sub(used);
        if left == 0 {
            break;
        }
        let part = cut(part, left as usize);
        buf.set_stringn(area.x + used, area.y + row, &part, left as usize, *style);
        used += width(&part) as u16;
    }
    used
}

/// Writes one line against the right edge. Returns the cells used.
pub fn right(buf: &mut Buffer, area: Rect, row: u16, text: &str, style: Style) -> u16 {
    let text = cut(text, area.width as usize);
    let w = width(&text) as u16;
    line(
        buf,
        Rect {
            x: area.right().saturating_sub(w),
            width: w,
            ..area
        },
        row,
        &text,
        style,
    )
}

/// Wrapped text from row `row`, skipping `skip` lines. Returns how many lines there are in all.
pub fn paragraph(
    buf: &mut Buffer,
    area: Rect,
    row: u16,
    skip: usize,
    body: &str,
    style: Style,
) -> usize {
    let lines = text::wrap(body, area.width as usize);
    for (i, l) in lines.iter().skip(skip).enumerate() {
        let Ok(at) = u16::try_from(i + row as usize) else {
            break;
        };
        if at >= area.height {
            break;
        }
        line(buf, area, at, l, style);
    }
    lines.len()
}

/// Empties a rectangle.
pub fn clear(buf: &mut Buffer, area: Rect, bg: Color) {
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].reset();
            buf[(x, y)].set_bg(bg).set_fg(theme::INK);
        }
    }
}

/// Lifts a row off the background, for the selected item.
pub fn lift(buf: &mut Buffer, area: Rect) {
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].set_bg(theme::LIFT);
        }
    }
}

/// The frame of what stands in front: four corners, a title on the top edge, and a note on the
/// right. Returns the room inside.
pub fn pane(buf: &mut Buffer, area: Rect, title: &str, note: &str) -> Rect {
    let area = area.intersection(buf.area);
    if area.width < 4 || area.height < 3 {
        return area;
    }
    let (r, b) = (area.right() - 1, area.bottom() - 1);
    for (x, y, g) in [
        (area.x, area.y, "┌"),
        (r, area.y, "┐"),
        (area.x, b, "└"),
        (r, b, "┘"),
    ] {
        buf[(x, y)].set_symbol(g).set_style(ink(theme::INK));
    }
    let top = Rect::new(area.x + 2, area.y, area.width - 4, 1);
    let used = line(buf, top, 0, title, bold(theme::INK));
    if !note.is_empty() && used + 2 + (width(note) as u16) <= top.width {
        right(buf, top, 0, note, ink(theme::FAINT));
    }
    Rect::new(area.x + 2, area.y + 1, area.width - 4, area.height - 2)
}

/// A bar of `area.width` cells on its first row. `mark` puts a tick on it.
pub fn bar(buf: &mut Buffer, area: Rect, value: f64, mark: Option<f64>, color: Color) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let w = f64::from(area.width);
    let halves = (value.clamp(0.0, 1.0) * w * 2.0).round() as u16;
    for i in 0..area.width {
        let cell = &mut buf[(area.x + i, area.y)];
        match halves.saturating_sub(i * 2) {
            0 => cell.set_symbol("─").set_fg(theme::HAIR),
            1 => cell.set_symbol("╾").set_fg(color),
            _ => cell.set_symbol("━").set_fg(color),
        };
    }
    if let Some(m) = mark {
        let i = ((m.clamp(0.0, 1.0) * w) as u16).min(area.width - 1);
        buf[(area.x + i, area.y)].set_symbol("┃").set_fg(theme::INK);
    }
}

/// The chance to pass, with the two limits the release rule reads it against.
pub fn chance(buf: &mut Buffer, area: Rect, p: f64, color: Color) {
    let area = row(area, 0).intersection(buf.area);
    if area.is_empty() {
        return;
    }
    bar(buf, area, p, None, color);
    for limit in [THRESHOLD_NEVER_BELOW, THRESHOLD_RELEASE_NOW] {
        let i = ((f64::from(area.width) * limit) as u16).min(area.width - 1);
        buf[(area.x + i, area.y)].set_symbol("╎").set_fg(theme::INK);
    }
}

/// Where a scrolled text stands, on the column right of `area`. Nothing when all of it shows.
pub fn scrollbar(buf: &mut Buffer, area: Rect, offset: usize, total: usize) {
    let seen = area.height as usize;
    let x = area.right();
    if total <= seen || seen == 0 || !buf.area.contains((x, area.y).into()) {
        return;
    }
    let size = (seen * seen / total).max(1);
    let room = seen - size;
    let at = (offset * room).div_ceil(total - seen).min(room);
    for i in 0..seen {
        let y = area.y + i as u16;
        if buf.area.contains((x, y).into()) {
            let on = (at..at + size).contains(&i);
            let (g, c) = if on {
                ("┃", theme::MUTE)
            } else {
                ("│", theme::HAIR)
            };
            buf[(x, y)].set_symbol(g).set_fg(c);
        }
    }
}

/// A verdict in plain words.
pub fn outcome(name: &str) -> &'static str {
    match name {
        "accepted" => "a real gain",
        "worse" => "a real loss",
        "level" => "no useful gain",
        "stopped" => "dropped early",
        "unresolved" => "could not tell",
        "rider" => "carried, not measurable here",
        _ => "",
    }
}

/// The same in the narrow column of a list.
pub fn short_outcome(name: &str) -> String {
    match name {
        "level" => "no gain".to_string(),
        "stopped" => "dropped early".to_string(),
        "unresolved" => "could not tell".to_string(),
        other => text::plain(other),
    }
}

/// What is said of a result that may not be read yet.
pub const SEALED: &str = "sealed until the judge has ruled";

/// A key and what it does. Returns the cells used, with the gap after it.
pub fn hint(buf: &mut Buffer, area: Rect, x: u16, key: &str, label: &str, ink_key: Color) -> u16 {
    let need = (width(key) + 1 + width(label)) as u16;
    if x + need > area.width {
        return 0;
    }
    let at = Rect {
        x: area.x + x,
        width: need,
        ..area
    };
    spans(
        buf,
        at,
        0,
        &[
            (key, bold(ink_key)),
            (" ", ink(theme::FAINT)),
            (label, ink(theme::FAINT)),
        ],
    );
    need + 3
}

/// The text being typed, wrapped, with its cursor. Scrolls so the cursor always shows.
pub fn editor(buf: &mut Buffer, area: Rect, composer: &Composer, blink: bool, placeholder: &str) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let (rows, cx, cy) = composer.layout(area.width as usize);
    let top = (cy + 1).saturating_sub(area.height as usize);
    if composer.text().is_empty() {
        line(buf, area, 0, placeholder, ink(theme::GHOST));
    }
    for (i, row) in rows.iter().skip(top).take(area.height as usize).enumerate() {
        line(buf, area, i as u16, row, ink(theme::INK));
    }
    if blink {
        let x = area.x + (cx as u16).min(area.width - 1);
        let cell = &mut buf[(x, area.y + (cy - top) as u16)];
        cell.set_bg(theme::INK).set_fg(theme::BG);
    }
}

/// Which row of a list is selected, held by its id so a reload never moves the choice.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cursor {
    id: Option<String>,
    index: usize,
    /// First visible line, kept between frames so the list does not jump.
    pub top: usize,
}

impl Cursor {
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn select(&mut self, id: impl Into<String>) {
        self.id = Some(id.into());
    }

    /// Finds the selected id again. When it is gone the row that took its place is selected.
    pub fn follow<S: AsRef<str>>(&mut self, ids: &[S]) {
        if let Some(i) = ids
            .iter()
            .position(|i| Some(i.as_ref()) == self.id.as_deref())
        {
            self.index = i;
            return;
        }
        self.index = self.index.min(ids.len().saturating_sub(1));
        self.id = ids.get(self.index).map(|i| i.as_ref().to_string());
    }

    pub fn step<S: AsRef<str>>(&mut self, ids: &[S], by: isize) {
        self.follow(ids);
        let last = ids.len().saturating_sub(1);
        self.index = self.index.saturating_add_signed(by).min(last);
        self.id = ids.get(self.index).map(|i| i.as_ref().to_string());
    }
}

/// A scrolled text. `max` is set while drawing, so every key stops at the end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scroll {
    pub at: usize,
    pub max: usize,
}

impl Scroll {
    pub fn by(&mut self, d: isize) {
        self.at = self.at.saturating_add_signed(d).min(self.max);
    }

    pub fn fit(&mut self, total: usize, room: u16) -> usize {
        self.max = total.saturating_sub(room as usize);
        self.at = self.at.min(self.max);
        self.at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_follows_its_record_and_not_its_row() {
        let mut c = Cursor::default();
        c.follow(&["a", "b", "c"]);
        c.step(&["a", "b", "c"], 1);
        assert_eq!(c.id(), Some("b"));
        c.follow(&["new", "a", "b", "c"]);
        assert_eq!((c.id(), c.index()), (Some("b"), 2));
        c.follow(&["new", "a"]);
        assert_eq!(c.id(), Some("a"));
        c.follow::<&str>(&[]);
        assert_eq!(c.id(), None);
    }

    #[test]
    fn every_part_survives_any_size() {
        for w in 0..12 {
            for h in 0..5 {
                let area = Rect::new(0, 0, w, h);
                let mut buf = Buffer::empty(area);
                let inner = pane(&mut buf, area, "Title", "12");
                bar(&mut buf, inner, 0.5, Some(1.0), theme::INK);
                scrollbar(&mut buf, inner, 3, 50);
                paragraph(&mut buf, inner, 0, 0, "some words to wrap", ink(theme::INK));
                hint(&mut buf, inner, 0, "q", "quit", theme::INK);
                editor(&mut buf, inner, &Composer::with("日本 text"), true, "");
            }
        }
    }
}
