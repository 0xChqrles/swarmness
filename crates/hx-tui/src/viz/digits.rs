//! Dot-matrix type: a 5 x 7 font for the few numbers worth reading from across a room, and the
//! letters of the name of the program.

use ratatui::buffer::Buffer;
use ratatui::style::Color;

/// Columns of a glyph, least significant bit on top.
fn glyph(c: char) -> [u8; 5] {
    match c.to_ascii_uppercase() {
        '0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        '1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        '2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
        '4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
        '7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
        'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'W' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
        '%' => [0x23, 0x13, 0x08, 0x64, 0x62],
        '+' => [0x08, 0x08, 0x3E, 0x08, 0x08],
        '\u{2212}' => [0x08, 0x08, 0x08, 0x08, 0x08],
        _ => [0; 5],
    }
}

/// Width of the ink of a glyph: a point does not take a full cell.
fn advance(c: char) -> i32 {
    match c {
        '.' => 2,
        '1' => 4,
        _ => 5,
    }
}

fn lit(c: char, x: i32, y: i32) -> bool {
    match c {
        '.' => x == 0 && y == 6,
        '1' => glyph(c)[x as usize + 1] >> y & 1 == 1,
        _ => glyph(c)[x as usize] >> y & 1 == 1,
    }
}

/// Width of `text` in font dots.
pub fn width(text: &str) -> i32 {
    text.chars().map(|c| advance(c) + 1).sum::<i32>() - 1
}

/// Large size: one half block per font dot. Four rows high, `width` columns wide.
pub fn large(buf: &mut Buffer, x: u16, y: u16, text: &str, ink: Color) {
    let mut left = x;
    for c in text.chars() {
        for (col, row) in (0..advance(c)).flat_map(|col| (0..4).map(move |row| (col, row))) {
            let at = (left + col as u16, y + row as u16);
            if !buf.area.contains(at.into()) {
                continue;
            }
            match (lit(c, col, row * 2), lit(c, col, row * 2 + 1)) {
                (true, true) => buf[at].set_char('▀').set_fg(ink).set_bg(ink),
                (true, false) => buf[at].set_char('▀').set_fg(ink),
                (false, true) => buf[at].set_char('▄').set_fg(ink),
                (false, false) => continue,
            };
        }
        left += advance(c) as u16 + 1;
    }
}
