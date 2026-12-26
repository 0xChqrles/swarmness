//! Colour. Ink on near-black, and colour only where it says something.

use ratatui::style::Color;

// ---------------------------------------------------------------------------
// Palette
//
// Ink on near-black. Colour is spent on four things only:
//   GAIN      a real gain, on its number and nowhere else
//   SIGNAL    something waits for the owner
//   STOP      stopped, frozen, refused, over a limit
//   SURPRISE  a result nobody expected
// In the window of `hx` each vendor also has one, on its accounts where they work. How much of a
// limit is used has a scale of its own, HEAT, from blue to red, on its dots and on its number. The
// lines of a change and the code in a text have those that they have everywhere.
// What is normal has no colour. Every colour also has a sign or a word, so nothing depends on
// seeing it.
// ---------------------------------------------------------------------------

pub const BG: Color = Color::Rgb(8, 8, 9);
/// A surface lifted off the background: selected rows, inputs, overlays.
pub const LIFT: Color = Color::Rgb(22, 22, 24);
/// Under what the owner said, so that it stands apart from the answers.
pub const SAID: Color = Color::Rgb(48, 48, 54);
/// Hairlines and empty tracks.
pub const HAIR: Color = Color::Rgb(52, 52, 55);
/// The faintest mark that still reads as a mark.
pub const GHOST: Color = Color::Rgb(72, 72, 76);
/// Labels, units, hints.
pub const FAINT: Color = Color::Rgb(118, 118, 122);
/// Secondary text.
pub const MUTE: Color = Color::Rgb(164, 164, 166);
/// The name of an account that is not chosen.
pub const NAME: Color = Color::Rgb(206, 206, 208);
/// Primary text.
pub const INK: Color = Color::Rgb(238, 238, 234);
/// A real gain.
pub const GAIN: Color = Color::Rgb(158, 214, 72);
/// Waiting for the owner.
pub const SIGNAL: Color = Color::Rgb(255, 92, 26);
/// Stopped, refused, over a limit.
pub const STOP: Color = Color::Rgb(255, 48, 64);

/// How much of a limit is used: from a light blue over violet and pink to red, and never green.
const HEAT: [(f64, Color); 8] = [
    (0.00, Color::Rgb(84, 206, 255)),
    (0.16, Color::Rgb(48, 146, 255)),
    (0.34, Color::Rgb(78, 92, 255)),
    (0.50, Color::Rgb(146, 72, 255)),
    (0.64, Color::Rgb(216, 60, 236)),
    (0.77, Color::Rgb(255, 56, 164)),
    (0.89, Color::Rgb(255, 66, 92)),
    (1.00, Color::Rgb(255, 48, 52)),
];

/// The accounts of each vendor.
pub const CLAUDE: Color = Color::Rgb(222, 128, 94);
pub const CHATGPT: Color = Color::Rgb(56, 190, 150);
pub const GEMINI: Color = Color::Rgb(104, 156, 255);

/// Lines that come into a file, lines that go, and code within a text. They can be read on a light
/// background too.
pub const IN: Color = Color::Rgb(70, 160, 90);
pub const OUT: Color = Color::Rgb(205, 85, 90);
pub const CODE: Color = Color::Rgb(125, 140, 215);

pub fn rgb(c: Color) -> (u8, u8, u8) {
    match c {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (238, 238, 234),
    }
}

/// `a` moved toward `b` by `t` in `0..=1`.
pub fn mix(a: Color, b: Color, t: f64) -> Color {
    let ((ar, ag, ab), (br, bg, bb)) = (rgb(a), rgb(b));
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    Color::Rgb(f(ar, br), f(ag, bg), f(ab, bb))
}

/// The colour of a used part, for its dots.
pub fn heat(used: f64) -> Color {
    let used = used.clamp(0.0, 1.0);
    let after = HEAT.iter().position(|(at, _)| used <= *at).unwrap_or(0);
    let ((from, low), (to, high)) = (HEAT[after.max(1) - 1], HEAT[after.max(1)]);
    mix(low, high, (used - from) / (to - from))
}

/// The same for its number, a little lighter: it is read.
pub fn heat_ink(used: f64) -> Color {
    mix(heat(used), Color::Rgb(255, 255, 255), 0.22)
}

/// Perceived brightness in `0..=255`.
pub fn luma(c: Color) -> f64 {
    let (r, g, b) = rgb(c);
    0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner: "no green, blue to red is cooler".
    #[test]
    fn a_used_part_is_never_green() {
        for step in 0..=1000 {
            for tone in [heat, heat_ink] {
                let (r, g, b) = rgb(tone(f64::from(step) / 1000.0));
                assert!(g < r.max(b), "{step}: {r} {g} {b}");
            }
        }
        let (r, _, b) = rgb(heat(0.0));
        assert!(b > r, "it begins blue");
        let (r, _, b) = rgb(heat(1.0));
        assert!(r > b, "and ends red");
        assert_eq!(heat(1.7), heat(1.0));
    }
}
