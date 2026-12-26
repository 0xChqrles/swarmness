//! A dot canvas on braille cells: 2 x 4 dots per terminal cell, one colour per cell.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::theme::luma;

/// Bit of each dot inside a braille cell, indexed `[row][column]`.
const DOT: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

/// Ordered 4 x 4 dither thresholds, in sixteenths.
const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// Threshold in `(0, 1)` of the ordered dither pattern at a dot. A tone above it is drawn.
pub fn dither(x: i32, y: i32) -> f64 {
    let (cx, cy) = (x.rem_euclid(4) as usize, y.rem_euclid(4) as usize);
    (f64::from(BAYER[cy][cx]) + 0.5) / 16.0
}

/// Dots waiting to be written into a buffer. Later or brighter dots win the colour of a cell.
pub struct Canvas {
    cols: usize,
    rows: usize,
    bits: Vec<u8>,
    ink: Vec<Option<Color>>,
}

impl Canvas {
    pub fn new(cols: u16, rows: u16) -> Self {
        let (cols, rows) = (cols as usize, rows as usize);
        Self {
            cols,
            rows,
            bits: vec![0; cols * rows],
            ink: vec![None; cols * rows],
        }
    }

    /// Width in dots.
    pub fn width(&self) -> i32 {
        (self.cols * 2) as i32
    }

    /// Height in dots.
    pub fn height(&self) -> i32 {
        (self.rows * 4) as i32
    }

    fn cell(&self, x: i32, y: i32) -> Option<(usize, u8)> {
        if x < 0 || y < 0 || x >= self.width() || y >= self.height() {
            return None;
        }
        let (x, y) = (x as usize, y as usize);
        Some(((y / 4) * self.cols + x / 2, DOT[y % 4][x % 2]))
    }

    /// Sets one dot. The brightest colour asked for in a cell is the one it gets.
    pub fn dot(&mut self, x: i32, y: i32, color: Color) {
        if let Some((i, bit)) = self.cell(x, y) {
            self.bits[i] |= bit;
            if self.ink[i].is_none_or(|old| luma(color) >= luma(old)) {
                self.ink[i] = Some(color);
            }
        }
    }

    /// Writes the dots into `area`, keeping each cell's background.
    pub fn blit(&self, buf: &mut Buffer, area: Rect) {
        let area = area.intersection(buf.area);
        for row in 0..self.rows.min(area.height as usize) {
            for col in 0..self.cols.min(area.width as usize) {
                let i = row * self.cols + col;
                if self.bits[i] == 0 {
                    continue;
                }
                let glyph = char::from_u32(0x2800 + u32::from(self.bits[i])).unwrap_or(' ');
                let cell = &mut buf[(area.x + col as u16, area.y + row as u16)];
                cell.set_char(glyph);
                if let Some(ink) = self.ink[i] {
                    cell.set_fg(ink);
                }
            }
        }
    }
}
