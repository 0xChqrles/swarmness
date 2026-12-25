//! Deterministic 30 FPS terminal animation engine:
//! - Critically-damped spring interpolators (`SpringValue`) for smooth gauges & probability meters
//! - Breathing supervisor heartbeat (`●`/`◉`/`○`) & Braille orbital spinner (`⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏`)
//! - Tactile card flash highlights
//! - Sliding bottom-right Toast notification queue with semantic accent borders & auto-fade

use std::collections::BTreeMap;

use ratatui::style::Color;

use crate::theme::{ACCENT_CYAN, SEM_AMBER, SEM_CRIMSON, SEM_EMERALD, SEM_GOLD, SEM_VIOLET};

/// 10-frame Braille orbital spinner for active legs and strategist turns.
pub const ORBIT_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Breathing heartbeat glyph sequence (`●` / `◉` / `○`).
pub const HEARTBEAT_FRAMES: [&str; 6] = ["●", "◉", "○", "○", "◉", "●"];

/// Critically-damped 1D spring for smooth, overshoot-free gauge & meter animation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringValue {
    pub value: f64,
    pub velocity: f64,
    pub target: f64,
    /// Natural angular frequency `omega` (higher = snappier). Default `14.0` settles in ~0.35s.
    pub omega: f64,
}

impl SpringValue {
    pub fn new(initial: f64, target: f64) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target,
            omega: 14.0,
        }
    }

    pub fn set_target(&mut self, target: f64) {
        self.target = target;
    }

    /// Exact analytical critically-damped spring step for `dt` seconds (always stable!).
    pub fn step(&mut self, dt: f64) {
        let dt = dt.clamp(0.0, 0.1);
        if dt <= 0.0 {
            return;
        }
        let delta = self.value - self.target;
        if delta.abs() < 1e-4 && self.velocity.abs() < 1e-4 {
            self.value = self.target;
            self.velocity = 0.0;
            return;
        }
        let w = self.omega;
        let exp = (-w * dt).exp();
        let new_delta = (delta + (self.velocity + w * delta) * dt) * exp;
        let new_vel = (self.velocity - (self.velocity + w * delta) * w * dt) * exp;
        self.value = self.target + new_delta;
        self.velocity = new_vel;
    }

    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < 1e-3 && self.velocity.abs() < 1e-3
    }
}

/// Semantic flavor of a sliding Toast notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Discovery,
    Decision,
    Warning,
    Danger,
    Info,
}

impl ToastKind {
    pub fn accent_color(self) -> Color {
        match self {
            Self::Success => SEM_EMERALD,
            Self::Discovery => SEM_GOLD,
            Self::Decision => SEM_VIOLET,
            Self::Warning => SEM_AMBER,
            Self::Danger => SEM_CRIMSON,
            Self::Info => ACCENT_CYAN,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Success => "✓",
            Self::Discovery => "★",
            Self::Decision => "◆",
            Self::Warning => "▲",
            Self::Danger => "✖",
            Self::Info => "●",
        }
    }
}

/// One bottom-right sliding toast message.
#[derive(Debug, Clone)]
pub struct Toast {
    pub title: String,
    pub body: String,
    pub kind: ToastKind,
    pub age_secs: f32,
    pub ttl_secs: f32,
}

impl Toast {
    pub fn new(kind: ToastKind, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            kind,
            age_secs: 0.0,
            ttl_secs: 4.0,
        }
    }

    /// Slide-in progress in `[0.0, 1.0]` over the first 0.22s, and slide-out over the last 0.25s.
    pub fn slide_progress(&self) -> f32 {
        let enter = (self.age_secs / 0.22).clamp(0.0, 1.0);
        let remaining = (self.ttl_secs - self.age_secs).max(0.0);
        let exit = (remaining / 0.25).clamp(0.0, 1.0);
        enter.min(exit)
    }

    pub fn is_expired(&self) -> bool {
        self.age_secs >= self.ttl_secs
    }
}

/// Central deterministic animation state ticked at 30 FPS (`dt ≈ 1/30 s`).
#[derive(Debug, Clone, Default)]
pub struct AnimState {
    pub frame: u64,
    pub elapsed_secs: f64,
    pub springs: BTreeMap<String, SpringValue>,
    pub flashes: BTreeMap<String, f32>,
    pub toasts: Vec<Toast>,
}

impl AnimState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances all animations deterministically by `dt_secs`.
    pub fn tick(&mut self, dt_secs: f64) {
        self.frame = self.frame.wrapping_add(1);
        self.elapsed_secs += dt_secs.max(0.0);

        for spring in self.springs.values_mut() {
            spring.step(dt_secs);
        }

        let dt_f32 = dt_secs as f32;
        self.flashes.retain(|_, intensity| {
            *intensity = (*intensity - dt_f32 * 2.4).max(0.0);
            *intensity > 0.01
        });

        for toast in &mut self.toasts {
            toast.age_secs += dt_f32;
        }
        self.toasts.retain(|t| !t.is_expired());
    }

    /// Sets a named spring's target, initializing from `0.0` so gauges glide in smoothly on first appear.
    pub fn set_spring_target(&mut self, key: impl Into<String>, target: f64) {
        let key = key.into();
        self.springs
            .entry(key)
            .and_modify(|s| s.set_target(target))
            .or_insert_with(|| SpringValue::new(0.0, target));
    }

    /// Reads the current animated value of a spring (or `fallback` if not registered).
    pub fn spring_value(&self, key: &str, fallback: f64) -> f64 {
        self.springs.get(key).map(|s| s.value).unwrap_or(fallback)
    }

    /// Triggers a brief tactile flash highlight on a card (`"cockpit"`, `"proposals"`, `"rate"`, etc.).
    pub fn trigger_flash(&mut self, key: impl Into<String>) {
        self.flashes.insert(key.into(), 1.0);
    }

    /// Current flash intensity in `[0.0, 1.0]` for a card key.
    pub fn flash_intensity(&self, key: &str) -> f32 {
        self.flashes.get(key).copied().unwrap_or(0.0)
    }

    /// Pushes a sliding toast notification (keeps at most 3 simultaneous toasts).
    pub fn push_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.toasts.push(Toast::new(kind, title, body));
        if self.toasts.len() > 3 {
            let excess = self.toasts.len() - 3;
            self.toasts.drain(0..excess);
        }
    }

    /// Resets view-local springs slightly toward 0.72× target on view switch for subtle tactile glide.
    pub fn nudge_springs_for_view_transition(&mut self) {
        for s in self.springs.values_mut() {
            s.value *= 0.82;
            s.velocity = 0.0;
        }
    }

    /// Current Braille spinner glyph (~10 Hz orbital motion).
    pub fn spinner_glyph(&self) -> &'static str {
        let idx = ((self.frame / 3) as usize) % ORBIT_FRAMES.len();
        ORBIT_FRAMES[idx]
    }

    /// Current breathing heartbeat glyph (~2.5 Hz pulse when live, hollow circle when down).
    pub fn heartbeat_glyph(&self, alive: bool) -> &'static str {
        if !alive {
            return "○";
        }
        let idx = ((self.frame / 6) as usize) % HEARTBEAT_FRAMES.len();
        HEARTBEAT_FRAMES[idx]
    }
}
