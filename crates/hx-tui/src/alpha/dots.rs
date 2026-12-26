//! How much of a limit is used, drawn as lights: a field of 100 dots, large digits, a line of ten.
//! In a field one dot is one percent. They light up in a spiral, from the middle outwards.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::fx::Depth;
use crate::kit::{bold, ink, line};
use crate::theme::{self, heat, mix, rgb};

const SIDE: usize = 10;

/// How large a field is: its cells from one dot to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Huge,
    Big,
    /// Two dots in one cell, above each other, and none between them.
    Small,
}

impl Size {
    pub const fn cells(self) -> (u16, u16) {
        match self {
            Self::Huge => (39, 20),
            Self::Big => (19, 10),
            Self::Small => (10, 5),
        }
    }
}

/// The number that is written, and so the dots that are lit. A little is not nothing.
pub fn percent(used: f64) -> usize {
    match (used * 100.0).round() {
        _ if used <= 0.0 => 0,
        n => (n as usize).clamp(1, 999),
    }
}

/// The places of the dots, as column and row, in the order in which they light up.
fn spiral() -> Vec<(usize, usize)> {
    let mut places = vec![(4, 4)];
    let (mut x, mut y) = (4, 4);
    for turn in 0.. {
        for _ in 0..turn / 2 + 1 {
            if places.len() == SIDE * SIDE {
                return places;
            }
            match turn % 4 {
                0 => x += 1,
                1 => y += 1,
                2 => x -= 1,
                _ => y -= 1,
            }
            places.push((x, y));
        }
    }
    places
}

/// Each row of dots: the colour of a lit one, and the colour of its light.
pub struct Field([[Option<(Color, Color)>; SIDE]; SIDE]);

impl Field {
    /// `is_on` is off for an account that is not selected: its colours are dark.
    pub fn used(used: f64, is_on: bool) -> Self {
        let lit = percent(used).min(100);
        Self::of(is_on, |k, _| {
            // Every ring has its colour, and all of them move toward that of the whole.
            let light = heat(part(k + 1, 100, used));
            // The end of the spiral shines: it is where the limit stands now.
            let head = [0.75, 0.5, 0.3, 0.15].get(lit.checked_sub(k + 1)?);
            let shines = head.filter(|_| lit - k <= 1 + lit / 12);
            Some((mix(light, WHITE, *shines.unwrap_or(&0.0)), light))
        })
    }

    /// The sign of something to add.
    pub fn plus(is_on: bool) -> Self {
        Self::of(is_on, |k, (x, y)| {
            let is_in = |a, b| (4..6).contains(&a) && (1..9).contains(&b);
            let light = heat((k + 1) as f64 / 100.0);
            (is_in(x, y) || is_in(y, x)).then_some((light, light))
        })
    }

    fn of(is_on: bool, lit: impl Fn(usize, (usize, usize)) -> Option<(Color, Color)>) -> Self {
        let mut field = [[None; SIDE]; SIDE];
        let dark = |c| if is_on { c } else { mix(c, theme::BG, 0.55) };
        for (k, (x, y)) in spiral().into_iter().enumerate() {
            field[y][x] = lit(k, (x, y)).map(|(dot, light)| (dark(dot), dark(light)));
        }
        Self(field)
    }

    pub fn draw(&self, buf: &mut Buffer, (left, top): (u16, u16), size: Size, depth: Depth) {
        let mut put = |x: usize, y: usize, words: &str, tone: Color| {
            let at = Rect::new(left + x as u16, top + y as u16, 3, 1);
            line(buf, at, 0, words, ink(tone));
        };
        match size {
            Size::Small => return self.draw_small(buf, (left, top), depth),
            Size::Big => {
                for (x, y, dot) in self.dots() {
                    match dot {
                        Some((tone, _)) => put(2 * x, y, "●", tone),
                        None => put(2 * x, y, "·", theme::GHOST),
                    }
                }
            }
            Size::Huge => {
                for (x, y, dot) in self.dots() {
                    if let Some((tone, _)) = dot {
                        put(4 * x, 2 * y, "███", tone);
                        put(4 * x, 2 * y + 1, "▀▀▀", tone);
                    } else {
                        put(4 * x + 1, 2 * y, "▄", theme::GHOST);
                    }
                }
            }
        }
        if depth == Depth::True {
            self.shine(buf, (left, top), size);
        }
    }

    fn dots(&self) -> impl Iterator<Item = (usize, usize, Option<(Color, Color)>)> + '_ {
        let rows = self.0.iter().enumerate();
        rows.flat_map(|(y, row)| row.iter().enumerate().map(move |(x, dot)| (x, y, *dot)))
    }

    fn draw_small(&self, buf: &mut Buffer, (left, top): (u16, u16), depth: Depth) {
        // Without many colours nothing may hang on what is behind a sign.
        let has_ground = matches!(depth, Depth::True | Depth::Indexed);
        let empty = mix(theme::BG, theme::HAIR, 0.5);
        for (x, y) in (0..SIDE * SIDE / 2).map(|i| (i % SIDE, i / SIDE)) {
            let at = (left + x as u16, top + y as u16);
            if !buf.area.contains(at.into()) {
                continue;
            }
            let [upper, lower] = [0, 1].map(|half| self.0[2 * y + half][x].map(|(dot, _)| dot));
            let (sign, tone, ground) = match (upper, lower) {
                (Some(a), Some(b)) if has_ground => ("▀", a, b),
                (Some(a), Some(_)) => ("█", a, empty),
                (Some(a), None) => ("▀", a, empty),
                (None, Some(b)) => ("▄", b, empty),
                (None, None) if has_ground => (" ", empty, empty),
                (None, None) => ("·", theme::GHOST, empty),
            };
            let cell = &mut buf[at];
            cell.set_symbol(sign).set_fg(tone);
            if has_ground {
                cell.set_bg(ground);
            }
        }
    }

    /// A soft light behind the lit dots, and a little around them.
    fn shine(&self, buf: &mut Buffer, (left, top): (u16, u16), size: Size) {
        let (wide, high) = match size {
            Size::Huge => (4.0, 2.0),
            _ => (2.0, 1.0),
        };
        let near = |cell: u16, from: u16, n: usize, step: f64| {
            let dot = f64::from(from) + n as f64 * step + (step - 1.0) / 2.0;
            (-((f64::from(cell) - dot) / step).powi(2) / 1.9).exp()
        };
        let (cells_wide, cells_high) = size.cells();
        let (air_x, air_y) = (2 * wide as u16, 2 * high as u16);
        let around = Rect {
            x: left.saturating_sub(air_x),
            y: top.saturating_sub(air_y),
            width: cells_wide + 2 * air_x,
            height: cells_high + 2 * air_y,
        };
        let around = around.intersection(buf.area);
        let weights = |cell, from, step| -> [f64; SIDE] {
            std::array::from_fn(|n| near(cell, from, n, step))
        };
        let across: Vec<_> = around.columns().map(|c| weights(c.x, left, wide)).collect();
        for at in around.rows() {
            // The light of each column of dots on this line: how much, and its colour.
            let down = weights(at.y, top, high);
            let mut columns = [[0.0; 4]; SIDE];
            for (x, y, dot) in self.dots() {
                if let Some((_, light)) = dot {
                    let (r, g, b) = rgb(light);
                    let light = [1.0, f64::from(r), f64::from(g), f64::from(b)];
                    for (all, one) in columns[x].iter_mut().zip(light) {
                        *all += down[y] * one;
                    }
                }
            }
            for (at, across) in at.columns().zip(&across) {
                let light = |i: usize| -> f64 {
                    let all = columns.iter().zip(across);
                    all.map(|(column, weight)| column[i] * weight).sum()
                };
                let sum = light(0);
                if sum > 0.02 {
                    let [r, g, b] = [1, 2, 3].map(|i| (light(i) / sum) as u8);
                    let strength = 0.15 * (sum / 5.2).min(1.0).powf(1.3);
                    let cell = &mut buf[(at.x, at.y)];
                    cell.set_bg(mix(cell.bg, Color::Rgb(r, g, b), strength));
                }
            }
        }
    }
}

const WHITE: Color = Color::Rgb(255, 255, 255);

/// Where the `n`th of `all` dots stands on the scale, when `used` is used.
fn part(n: usize, all: usize, used: f64) -> f64 {
    let own = n as f64 / all as f64;
    own + (used - own) * 0.38
}

/// Ten dots on one line. Only what is full has all of them, and only nothing has none.
pub fn strip(buf: &mut Buffer, at: Rect, used: f64, is_on: bool) {
    let lit = match percent(used) {
        0 => 0,
        n @ 1..=99 => ((n + 5) / 10).clamp(1, 9),
        _ => 10,
    };
    for n in 0..10 {
        let at = Rect::new(at.x + n, at.y, at.width.saturating_sub(n), 1);
        let n = usize::from(n);
        if n < lit {
            let tone = heat(part(n + 1, 10, used));
            let dark = if is_on { 0.0 } else { 0.55 };
            line(buf, at, 0, "●", ink(mix(tone, theme::BG, dark)));
        } else {
            line(buf, at, 0, "·", ink(theme::GHOST));
        }
    }
}

/// The digits, as five rows of three dots.
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 1, 1, 1],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];

/// `61 %` in digits that are three rows high. Returns the cells it takes.
pub fn number(buf: &mut Buffer, at: Rect, used: f64, tone: Color) -> u16 {
    let mut x = 0;
    for digit in percent(used).to_string().bytes() {
        let digit = DIGITS[usize::from(digit - b'0')];
        for y in 0..3 {
            let bits = |y: usize| digit.get(y).copied().unwrap_or_default();
            let sign = |n: u8| match (bits(2 * y) >> n & 1, bits(2 * y + 1) >> n & 1) {
                (1, 1) => '█',
                (1, _) => '▀',
                (_, 1) => '▄',
                _ => ' ',
            };
            let words: String = [2, 1, 0].map(sign).into_iter().collect();
            let at = Rect::new(at.x + x, at.y, at.width.saturating_sub(x), at.height);
            line(buf, at, y as u16, &words, ink(tone));
        }
        x += 4;
    }
    let after = Rect::new(at.x + x, at.y, at.width.saturating_sub(x), at.height);
    x + line(buf, after, 2, "%", bold(tone))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const DEPTHS: [Depth; 4] = [Depth::True, Depth::Indexed, Depth::Basic, Depth::None];

    fn lit(field: &Field, size: Size, depth: Depth) -> usize {
        let (wide, high) = size.cells();
        let mut buf = Buffer::empty(Rect::new(0, 0, wide, high));
        field.draw(&mut buf, (0, 0), size, depth);
        let empty = mix(theme::BG, theme::HAIR, 0.5);
        let dots = buf.content.iter().map(|cell| match (size, cell.symbol()) {
            (Size::Huge, "█") | (Size::Big, "●") => 1,
            (Size::Small, "█") => 2,
            (Size::Small, "▀") if ![empty, Color::Reset].contains(&cell.bg) => 2,
            (Size::Small, "▀" | "▄") => 1,
            _ => 0,
        });
        // The largest ones are three cells wide.
        dots.sum::<usize>() / if size == Size::Huge { 3 } else { 1 }
    }

    #[test]
    fn as_many_dots_are_lit_as_the_number_says() {
        for (used, says) in [
            (0.0, 0),
            (0.001, 1),
            (0.09, 9),
            (0.205, 21),
            (0.61, 61),
            (0.999, 100),
            (1.0, 100),
        ] {
            assert_eq!(percent(used), says);
            for (size, depth) in [Size::Huge, Size::Big, Size::Small]
                .into_iter()
                .flat_map(|size| DEPTHS.map(|depth| (size, depth)))
            {
                for is_on in [true, false] {
                    let field = Field::used(used, is_on);
                    assert_eq!(lit(&field, size, depth), says, "{used} {size:?} {depth:?}");
                }
            }
        }
        // More than all of it is written, and the field is full.
        assert_eq!(percent(1.7), 170);
        assert_eq!(lit(&Field::used(1.7, true), Size::Big, Depth::True), 100);
    }

    #[test]
    fn the_spiral_goes_to_every_place_once() {
        let all = spiral();
        assert_eq!(all.len(), 100);
        assert!(all.iter().all(|(x, y)| *x < SIDE && *y < SIDE));
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), 100);
        let is_next =
            |two: &[(usize, usize)]| two[0].0.abs_diff(two[1].0) + two[0].1.abs_diff(two[1].1) == 1;
        assert!(all.windows(2).all(is_next));
    }

    #[test]
    fn a_line_is_full_only_when_all_is_used() {
        for (used, dots) in [(0.0, 0), (0.01, 1), (0.61, 6), (0.97, 9), (1.0, 10)] {
            let area = Rect::new(0, 0, 10, 1);
            let mut buf = Buffer::empty(area);
            strip(&mut buf, area, used, true);
            let lit = buf.content.iter().filter(|c| c.symbol() == "●").count();
            assert_eq!(lit, dots, "{used}");
        }
    }

    #[test]
    fn everything_survives_any_place() {
        for (w, h) in [(0, 0), (1, 1), (5, 3), (20, 9)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            for size in [Size::Huge, Size::Big, Size::Small] {
                for depth in DEPTHS {
                    Field::used(1.0, true).draw(&mut buf, (w / 2, h / 2), size, depth);
                    Field::plus(true).draw(&mut buf, (w + 3, h + 3), size, depth);
                }
            }
            strip(&mut buf, area, 0.5, false);
            number(&mut buf, area, 1.0, theme::INK);
        }
    }
}
