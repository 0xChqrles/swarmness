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
// limit is left has a scale of its own, HEAT, from blue to red, on its dots and on its number. The
// lines of a change and the code in a text have those that they have everywhere.
// The part in front has a light under its name, and the dashboard one in its chart while it runs.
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
/// Primary text.
pub const INK: Color = Color::Rgb(238, 238, 234);
/// A real gain.
pub const GAIN: Color = Color::Rgb(158, 214, 72);
/// Waiting for the owner.
pub const SIGNAL: Color = Color::Rgb(255, 92, 26);
/// Stopped, refused, over a limit.
pub const STOP: Color = Color::Rgb(255, 48, 64);

/// How much of a limit is left, by the used part: a light blue while it is whole, then violet and
/// pink, and red when little is left. Never green.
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

/// The page of the accounts: the ground of a tile, of the chosen one, and of a key.
pub const TILE: Color = Color::Rgb(16, 16, 20);
pub const RAISED: Color = Color::Rgb(35, 35, 44);
pub const KEY: Color = Color::Rgb(66, 66, 75);
/// Its words, from the name of an account down: they stand on a lighter ground than others.
pub const NAME: Color = Color::Rgb(222, 222, 226);
pub const SOFT: Color = Color::Rgb(188, 188, 196);
pub const QUIET: Color = Color::Rgb(152, 152, 162);
/// An account that is off.
pub const GREY: Color = Color::Rgb(136, 136, 144);
/// A dot that is not lit, and the edge of the free tile.
pub const UNLIT: Color = Color::Rgb(60, 60, 68);
pub const EDGE: Color = Color::Rgb(74, 74, 82);
/// The place of the dashboard while there is none: its edge, and the dots of its chart, fainter than
/// those of a limit.
pub const DASH: Color = Color::Rgb(98, 98, 110);
pub const SKETCH: Color = Color::Rgb(44, 44, 51);
/// On a tab: how many are at work, and that a limit is used up.
pub const AT_WORK: Color = Color::Rgb(38, 56, 132);
pub const OVER: Color = Color::Rgb(190, 38, 66);
/// An address to open.
pub const LINK: Color = Color::Rgb(140, 158, 255);
/// The switch, and its knob.
pub const ON: Color = Color::Rgb(42, 68, 176);
pub const OFF: Color = Color::Rgb(58, 58, 66);
pub const KNOB: Color = Color::Rgb(244, 244, 248);
/// What keeps an account from being used, and an answer that takes something away.
pub const WARN: Color = Color::Rgb(255, 120, 96);
pub const SURE: Color = Color::Rgb(255, 150, 140);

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

/// The light under the tab in front and in the chart of the dashboard, from 0 to 1: blue, violet and
/// pink. It never gets red, which is for what is used up.
pub fn beam(place: f64) -> Color {
    heat(0.10 + 0.62 * place)
}

/// The colour of a used part for its number, a little lighter: it is read.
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
