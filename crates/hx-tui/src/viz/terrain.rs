//! The range: pools of gain drawn as hills over a sea of instrument noise.
//!
//! What the picture says, and nothing else:
//! - the height of a hill is a measured value (a ceiling, or a gain when no ceiling was measured);
//! - its width grows with the standard error, so a vague number makes a vague hill;
//! - the part that is lit is the gain already won, from the ground up;
//! - the waves are as high as the instrument's own noise, on the same scale as the hills.

use ratatui::style::Color;

use crate::theme::{self, heat, mix};
use crate::viz::canvas::{dither, Canvas};

/// One hill, in the units of the scale given to [`Scene`].
#[derive(Debug, Clone, PartialEq)]
pub struct Hill {
    /// Place on the ground, each in `-1..=1`. `y` grows away from the viewer.
    pub x: f64,
    pub y: f64,
    pub height: f64,
    /// Gain already won, lit from the ground up.
    pub won: f64,
    pub se: f64,
    /// Under embargo: drawn as fog, without a height.
    pub fog: bool,
}

/// Everything needed to draw one frame of the range.
pub struct Scene<'a> {
    pub hills: &'a [Hill],
    /// Value that reaches the top of the canvas.
    pub scale: f64,
    /// Height of the waves, in the same units.
    pub noise: f64,
    pub time: f64,
    pub selected: Option<usize>,
}

/// Where a hill's summit landed, in dots, so its name can be attached to it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summit {
    pub x: f64,
    pub y: f64,
}

/// Ground position of the `i`-th hill: a sunflower spiral, so a new hill never moves the others.
pub fn place(i: usize) -> (f64, f64) {
    let r = 0.16 + 0.27 * (i as f64).sqrt();
    let a = i as f64 * 2.399_963_229_7 + 2.5;
    (
        (r * a.cos()).clamp(-0.92, 0.92),
        (r * a.sin() * 0.9).clamp(-0.85, 0.85),
    )
}

/// How far from the middle the `i`-th hill stands on the screen, for keys that move left and right.
pub fn across(i: usize) -> f64 {
    let (x, y) = place(i);
    x * spread(y)
}

/// Half the width of the ground, as a share of the canvas. It narrows with distance.
fn spread(y: f64) -> f64 {
    0.56 - 0.115 * (y + 1.0) / 2.0
}

struct Camera {
    w: f64,
    h: f64,
    scale: f64,
}

impl Camera {
    fn ground(&self, y: f64) -> f64 {
        // Rows bunch up toward the horizon.
        let t = (y + 1.0) / 2.0;
        self.h * (0.985 - 0.50 * t.powf(0.82))
    }

    fn spread(&self, y: f64) -> f64 {
        self.w * spread(y)
    }

    fn lift(&self, z: f64, y: f64) -> f64 {
        let near = 1.06 - 0.12 * (y + 1.0) / 2.0;
        // Two lines stay free above the highest hill for its name.
        let rise = (self.h * 0.5 - 20.0).clamp(self.h * 0.36, self.h * 0.44);
        rise * near * (z / self.scale)
    }
}

fn wave(x: f64, y: f64, t: f64) -> f64 {
    let a = (x * 9.0 + t * 0.55).sin() * (y * 7.0 - t * 0.38).cos();
    let b = (x * 21.0 - y * 13.0 + t * 0.9).sin() * 0.45;
    let c = (x * 37.0 + y * 29.0 - t * 1.3).sin() * 0.22;
    (a + b + c) / 1.67
}

/// Draws the scene and returns the summits of the hills, in the order given. The crest of the
/// `surprises` has the colour of what nobody expected.
pub fn draw(canvas: &mut Canvas, scene: &Scene<'_>, surprises: &[usize]) -> Vec<Summit> {
    let (w, h) = (f64::from(canvas.width()), f64::from(canvas.height()));
    let cam = Camera {
        w,
        h,
        scale: scene.scale.max(1e-9),
    };
    let placed: Vec<(f64, f64, f64)> = scene
        .hills
        .iter()
        .map(|hill| {
            let vague = (hill.se / hill.height.abs().max(1e-9)).clamp(0.0, 1.0);
            (hill.x, hill.y, 0.115 + 0.20 * vague)
        })
        .collect();

    let rows = (canvas.height() / 3).clamp(10, 46);
    let mut roof = vec![f64::INFINITY; canvas.width().max(0) as usize];
    for r in 0..rows {
        let y = -1.0 + 2.0 * f64::from(r) / f64::from(rows - 1);
        let base = cam.ground(y);
        let spread = cam.spread(y);
        let depth = (y + 1.0) / 2.0;
        let mut prev: Option<f64> = None;
        for px in 0..canvas.width() {
            let x = (f64::from(px) - w / 2.0) / spread;
            if x.abs() > 1.02 {
                prev = None;
                continue;
            }
            // Edges of the plate dissolve instead of ending on a line.
            let edge = ((1.02 - x.abs()) / 0.22)
                .min((1.0 - depth) / 0.12 + 0.35)
                .clamp(0.0, 1.0);
            let ripple = wave(x, y, scene.time) * scene.noise;
            let (mut z, mut owner, mut share) = (0.0_f64, None, 0.0_f64);
            for (i, (hill, &(hx, hy, s))) in scene.hills.iter().zip(&placed).enumerate() {
                let (dx, dy) = (x - hx, (y - hy) * 0.72);
                let d2 = (dx * dx + dy * dy) / (s * s);
                if d2 > 9.0 {
                    continue;
                }
                let crag =
                    1.0 + 0.10 * ((dx * 31.0 + hx * 17.0).sin() * (dy * 27.0 + hy * 11.0).cos());
                let bump = (-d2 * 0.9).exp() * crag;
                let part = hill.height.max(0.0) * bump;
                if part > z {
                    z = part;
                }
                if bump > share {
                    share = bump;
                    owner = Some(i);
                }
            }
            let sy = base - cam.lift(z + ripple * (1.0 - share).max(0.12), y);
            let top = roof[px as usize];
            let from = prev.unwrap_or(sy);
            prev = Some(sy);
            if sy < top {
                roof[px as usize] = sy;
                let ink = match owner.filter(|_| share > 0.10) {
                    Some(i) if share > 0.72 && surprises.contains(&i) => theme::SURPRISE,
                    Some(i) => hill_ink(scene, i, z, share, depth),
                    None => mix(theme::GHOST, theme::BG, 0.25 + 0.55 * depth),
                };
                let lo = sy.min(from).max(0.0);
                let hi = sy.max(from).min(top - 1.0).max(sy);
                let mut yy = lo.max(sy);
                while yy <= hi {
                    if edge >= 0.99 || edge > dither(px, r) {
                        canvas.dot(px, yy.round() as i32, ink);
                    }
                    yy += 1.0;
                }
            }
        }
    }

    scene
        .hills
        .iter()
        .zip(&placed)
        .map(|(hill, &(x, y, _))| Summit {
            x: w / 2.0 + x * cam.spread(y),
            y: cam.ground(y) - cam.lift(hill.height.max(0.0), y),
        })
        .collect()
}

fn hill_ink(scene: &Scene<'_>, i: usize, z: f64, share: f64, depth: f64) -> Color {
    let hill = &scene.hills[i];
    let chosen = scene.selected == Some(i);
    if hill.fog {
        return mix(theme::GHOST, theme::BG, 0.2);
    }
    let shade = 0.30 * depth;
    if z <= hill.won && hill.won > 0.0 {
        let c = heat((z / scene.scale).clamp(0.0, 1.0));
        let rest = if chosen || scene.selected.is_none() {
            0.0
        } else {
            0.12
        };
        return mix(c, theme::BG, (shade * 0.5 + rest).min(0.8));
    }
    let ink = if chosen { theme::INK } else { theme::FAINT };
    let foot = (1.0 - share) * 0.55;
    mix(ink, theme::BG, (shade + foot).min(0.85))
}
