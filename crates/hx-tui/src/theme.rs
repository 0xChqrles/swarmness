//! Precision Mission Control palette, styles, badges, sub-cell gauges, and sparklines.
//!
//! Obsidian dark mode with crisp high-contrast telemetry, SSH-safe Unicode block elements,
//! and semantic status pills.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};

// ---------------------------------------------------------------------------
// Obsidian Dark Mode Palette
// ---------------------------------------------------------------------------

/// Deep obsidian canvas background.
pub const BG_CANVAS: Color = Color::Rgb(10, 13, 18);
/// Elevated surface card background.
pub const BG_CARD: Color = Color::Rgb(17, 22, 32);
/// Panel header / strip background.
pub const BG_HEADER: Color = Color::Rgb(22, 29, 43);
/// Subtle selected row highlight.
pub const BG_SELECTED: Color = Color::Rgb(28, 39, 58);
/// Flash / tactile feedback tint.
pub const BG_FLASH: Color = Color::Rgb(34, 54, 78);

/// Hairline structural border.
pub const BORDER_DIM: Color = Color::Rgb(38, 49, 68);
/// Active focus glow (ice cyan).
pub const ACCENT_CYAN: Color = Color::Rgb(56, 189, 248);

/// Verified / Pass / Promoted / Ledger Truth (Emerald).
pub const SEM_EMERALD: Color = Color::Rgb(16, 185, 129);
/// Unsteered Surprise / Discovery (Luminous Gold).
pub const SEM_GOLD: Color = Color::Rgb(245, 158, 11);
/// Owner Decision / Proposal (Electric Violet).
pub const SEM_VIOLET: Color = Color::Rgb(167, 139, 250);
/// Caution / Approaching Pace (Coral Amber).
pub const SEM_AMBER: Color = Color::Rgb(251, 146, 60);
/// Danger / Frozen / Refused / STOP (Crimson).
pub const SEM_CRIMSON: Color = Color::Rgb(244, 63, 94);

/// Primary crisp text.
pub const TEXT_PRIMARY: Color = Color::Rgb(226, 232, 240);
/// Secondary descriptive text.
pub const TEXT_SECONDARY: Color = Color::Rgb(148, 163, 184);
/// Muted metadata / labels.
pub const TEXT_MUTED: Color = Color::Rgb(100, 116, 139);
/// Dark ink for text inside filled semantic pills.
pub const INK_DARK: Color = Color::Rgb(10, 13, 18);

/// 8-step sub-cell horizontal progress blocks (`1/8` .. `8/8`).
const SUBCELL_BLOCKS: [char; 8] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];

/// 8-step vertical sparkline levels.
const SPARK_BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

// ---------------------------------------------------------------------------
// Styles & Cards
// ---------------------------------------------------------------------------

pub fn canvas_style() -> Style {
    Style::default().bg(BG_CANVAS).fg(TEXT_PRIMARY)
}

pub fn card_style() -> Style {
    Style::default().bg(BG_CARD).fg(TEXT_PRIMARY)
}

pub fn header_style() -> Style {
    Style::default().bg(BG_HEADER).fg(TEXT_PRIMARY)
}

pub fn selected_style() -> Style {
    Style::default()
        .bg(BG_SELECTED)
        .fg(TEXT_PRIMARY)
        .add_modifier(Modifier::BOLD)
}

pub fn muted_style() -> Style {
    Style::default().fg(TEXT_MUTED)
}

pub fn secondary_style() -> Style {
    Style::default().fg(TEXT_SECONDARY)
}

/// Constructs a rounded Mission Control card with optional active focus glow or flash accent.
pub fn card_block<'a>(title: impl Into<Line<'a>>, focused: bool, flash: f32) -> Block<'a> {
    let border_color = if flash > 0.25 {
        SEM_EMERALD
    } else if focused {
        ACCENT_CYAN
    } else {
        BORDER_DIM
    };
    let bg = if flash > 0.35 { BG_FLASH } else { BG_CARD };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(bg).fg(TEXT_PRIMARY))
        .title(title)
}

/// Constructs a rounded card with an explicit semantic border color (e.g., emerald Ledger Truth,
/// crimson LEG_RUNNING guard, violet proposal spotlight).
pub fn accent_card_block<'a>(title: impl Into<Line<'a>>, border: Color) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border))
        .style(Style::default().bg(BG_CARD).fg(TEXT_PRIMARY))
        .title(title)
}

// ---------------------------------------------------------------------------
// Badge Pills
// ---------------------------------------------------------------------------

/// High-contrast filled pill badge (e.g. ` PASS `, ` UNSTEERED `, ` EMBARGOED `).
pub fn pill<'a>(label: impl Into<String>, bg: Color) -> Span<'a> {
    Span::styled(
        format!(" {} ", label.into()),
        Style::default()
            .bg(bg)
            .fg(INK_DARK)
            .add_modifier(Modifier::BOLD),
    )
}

/// Subtle outlined/tinted tag pill for secondary telemetry labels.
pub fn soft_pill<'a>(label: impl Into<String>, fg: Color) -> Span<'a> {
    Span::styled(
        format!(" {} ", label.into()),
        Style::default()
            .bg(BG_HEADER)
            .fg(fg)
            .add_modifier(Modifier::BOLD),
    )
}

/// Family badge pill (`Claude` / `GPT` / `Gemini`).
pub fn family_pill<'a>(family: &str) -> Span<'a> {
    match family.to_ascii_lowercase().as_str() {
        "claude" | "anthropic" => soft_pill("Claude", SEM_AMBER),
        "gpt" | "codex" | "openai" => soft_pill("GPT", SEM_EMERALD),
        "gemini" | "agy" | "google" => soft_pill("Gemini", ACCENT_CYAN),
        other => soft_pill(other.to_string(), TEXT_SECONDARY),
    }
}

/// Outcome / leg state pill.
pub fn state_pill<'a>(state: &str) -> Span<'a> {
    match state.to_ascii_lowercase().as_str() {
        "running" | "starting" => pill(state.to_ascii_uppercase(), ACCENT_CYAN),
        "accepted" | "confirmed" | "pass" | "yes" | "done" | "approved" => {
            pill(state.to_ascii_uppercase(), SEM_EMERALD)
        }
        "provisional" | "waiting" | "staged" | "rider" => {
            pill(state.to_ascii_uppercase(), SEM_VIOLET)
        }
        "closed" => soft_pill("CLOSED", TEXT_SECONDARY),
        "worse" | "stopped" | "refused" | "rejected" | "lost" | "no" | "frozen" => {
            pill(state.to_ascii_uppercase(), SEM_CRIMSON)
        }
        "unknown" | "level" | "unresolved" | "stale" => pill(state.to_ascii_uppercase(), SEM_AMBER),
        other => soft_pill(other.to_ascii_uppercase(), TEXT_SECONDARY),
    }
}

// ---------------------------------------------------------------------------
// Precision Unicode Gauges & Sparklines
// ---------------------------------------------------------------------------

/// Renders a smooth 8-step sub-cell horizontal bar (`▏▎▍▌▋▊▉█`) of exact character width `width`,
/// with an optional reserve-threshold tick marker `│` at `marker_frac` (in `0.0..=1.0`).
pub fn precision_bar_spans<'a>(
    value_frac: f64,
    width: usize,
    fill_color: Color,
    marker_frac: Option<f64>,
    marker_color: Color,
) -> Vec<Span<'a>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = value_frac.clamp(0.0, 1.0);
    let total_eighths = (clamped * (width as f64) * 8.0).round() as usize;
    let full_cells = total_eighths / 8;
    let rem_eighth = total_eighths % 8;

    let marker_col = marker_frac
        .map(|m| (m.clamp(0.0, 1.0) * (width.saturating_sub(1) as f64)).round() as usize);

    let mut spans = Vec::with_capacity(width);
    for col in 0..width {
        if marker_col == Some(col) {
            let bg = if col < full_cells {
                BG_HEADER
            } else {
                BG_CANVAS
            };
            spans.push(Span::styled(
                "│",
                Style::default()
                    .fg(marker_color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ));
            continue;
        }
        if col < full_cells {
            spans.push(Span::styled(
                "█",
                Style::default().fg(fill_color).bg(BG_CANVAS),
            ));
        } else if col == full_cells && rem_eighth > 0 {
            let ch = SUBCELL_BLOCKS[rem_eighth - 1];
            spans.push(Span::styled(
                ch.to_string(),
                Style::default().fg(fill_color).bg(BG_CANVAS),
            ));
        } else {
            spans.push(Span::styled(
                "░",
                Style::default().fg(BORDER_DIM).bg(BG_CANVAS),
            ));
        }
    }
    spans
}

/// Renders a Unicode sparkline (`▁▂▃▄▅▆▇█`) for a series of values.
pub fn sparkline_string(values: &[f64]) -> String {
    if values.is_empty() {
        return "────────".to_string();
    }
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max - min).abs();
    values
        .iter()
        .map(|&v| {
            let norm = if span < 1e-9 {
                0.5
            } else {
                ((v - min) / span).clamp(0.0, 1.0)
            };
            let idx = ((norm * 7.0).round() as usize).min(7);
            SPARK_BLOCKS[idx]
        })
        .collect()
}

/// Parses a line of text and highlights bracketed ledger record-ID citations like `[v12]`,
/// `[c04, measured]`, `[l07]` as luminous cyan chips.
pub fn styled_citation_spans(text: &str, base_style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        if open > 0 {
            spans.push(Span::styled(rest[..open].to_string(), base_style));
        }
        let after = &rest[open..];
        if let Some(close) = after.find(']') {
            let token = &after[..=close];
            let inside = &after[1..close];
            let looks_like_id = inside
                .split(',')
                .next()
                .map(str::trim)
                .is_some_and(is_ledger_id_token);
            if looks_like_id {
                spans.push(Span::styled(
                    token.to_string(),
                    Style::default()
                        .bg(BG_HEADER)
                        .fg(ACCENT_CYAN)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::styled(token.to_string(), base_style));
            }
            rest = &after[close + 1..];
        } else {
            spans.push(Span::styled(after.to_string(), base_style));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_string(), base_style));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base_style));
    }
    spans
}

fn is_ledger_id_token(tok: &str) -> bool {
    let Some(pos) = tok.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    if pos == 0 {
        return false;
    }
    let prefix = &tok[..pos];
    let digits = &tok[pos..];
    matches!(
        prefix,
        "v" | "c" | "l" | "q" | "p" | "b" | "x" | "g" | "k" | "m" | "o" | "pr" | "sr" | "a" | "r"
    ) && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Computes a centered rectangle of `(percent_x, percent_y)` clamped to sensible minimums.
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let w = ((area.width as u32 * percent_x as u32) / 100)
        .clamp(24.min(area.width as u32), area.width as u32) as u16;
    let h = ((area.height as u32 * percent_y as u32) / 100)
        .clamp(8.min(area.height as u32), area.height as u32) as u16;
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

/// Takes up to `max_chars` Unicode scalar values without ever panicking on UTF-8 boundaries.
pub fn take_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Keeps the trailing `max_chars` Unicode scalar values so single-line composers keep the cursor
/// visible on long inputs (prefixing `…` when clipped on the left).
pub fn tail_window(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let skip = count.saturating_sub(max_chars - 1);
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    out.push('…');
    out.extend(s.chars().skip(skip));
    out
}

/// Truncates a string to fit `max_chars` cleanly with an ellipsis `…`.
pub fn truncate_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}
