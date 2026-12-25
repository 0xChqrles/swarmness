//! `[6] System` — Bench Queue Metrics, `hx doctor` D-01..D-25 Grid, Attestations,
//! and Interactive Owner Controls (`[L]` lease +12h, `[P]` pause/resume, `[S]` STOP modal, `[r]` refresh).

use chrono::Duration;
use hx_bench::morning::format_duration_short;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::app::App;
use crate::theme::{
    card_block, muted_style, pill, secondary_style, soft_pill, truncate_ellipsis, ACCENT_CYAN,
    SEM_AMBER, SEM_CRIMSON, SEM_EMERALD, SEM_GOLD, SEM_VIOLET, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let top_h = if area.height >= 26 {
        9
    } else if area.height >= 16 {
        7
    } else {
        5
    };
    let min_doc = if area.height < 16 { 3 } else { 8 };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(min_doc)])
        .split(area);

    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(rows[0]);

    render_bench_metrics(frame, app, top_cols[0]);
    render_owner_controls(frame, app, top_cols[1]);
    render_doctor_grid(frame, app, rows[1]);
}

fn render_bench_metrics(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let block = card_block(
        Line::from(vec![Span::styled(
            " BENCH & CARD TELEMETRY ",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        )]),
        false,
        app.anim.flash_intensity("refresh"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let compact = inner.width < 46;
    if let Some(ref status) = app.snapshot.status {
        let wait_s = status
            .card
            .median_wait_s
            .map(|w| format!("{w:.1}s"))
            .unwrap_or_else(|| "—".to_string());
        let freeze_pill = if status.card.frozen {
            pill("FROZEN", SEM_CRIMSON)
        } else {
            pill("OPEN", SEM_EMERALD)
        };
        if compact {
            lines.push(Line::from(vec![
                Span::styled(" Q:", muted_style()),
                Span::styled(
                    format!("{}", status.card.queued_jobs),
                    Style::default().fg(TEXT_PRIMARY),
                ),
                Span::styled(" R:", muted_style()),
                Span::styled(
                    format!("{}", status.card.running_jobs),
                    Style::default().fg(ACCENT_CYAN),
                ),
                Span::styled(" │ Wait:", muted_style()),
                Span::styled(wait_s, secondary_style()),
            ]));
            lines.push(Line::from(vec![
                Span::styled(" Hrs:", muted_style()),
                Span::styled(
                    format!("{:.1}h", status.card.hours_worked),
                    Style::default().fg(SEM_EMERALD),
                ),
                Span::styled(" │ Lost:", muted_style()),
                Span::styled(
                    format!("{:.1}h", status.card.hours_lost),
                    Style::default().fg(if status.card.hours_lost > 0.0 {
                        SEM_AMBER
                    } else {
                        TEXT_SECONDARY
                    }),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled(" Accept: ", muted_style()),
                freeze_pill,
            ]));
            lines.push(Line::from(vec![
                Span::styled(" Attest:", muted_style()),
                Span::styled(
                    format!("{}", status.attestations.len()),
                    Style::default().fg(SEM_VIOLET),
                ),
                Span::styled(" │ Legs:", muted_style()),
                Span::styled(
                    format!("{}a/{}w", status.active_legs, status.waiting_legs),
                    secondary_style(),
                ),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled(" Queue: ", muted_style()),
                Span::styled(
                    format!("{} queued", status.card.queued_jobs),
                    Style::default().fg(TEXT_PRIMARY),
                ),
                Span::styled("  │  ", muted_style()),
                Span::styled(
                    format!("{} running", status.card.running_jobs),
                    Style::default().fg(ACCENT_CYAN),
                ),
                Span::styled("  │  Wait: ", muted_style()),
                Span::styled(wait_s, secondary_style()),
            ]));
            lines.push(Line::from(vec![
                Span::styled(" Hours: ", muted_style()),
                Span::styled(
                    format!("{:.2}h worked", status.card.hours_worked),
                    Style::default().fg(SEM_EMERALD),
                ),
                Span::styled("  │  ", muted_style()),
                Span::styled(
                    format!("{:.2}h lost", status.card.hours_lost),
                    Style::default().fg(if status.card.hours_lost > 0.0 {
                        SEM_AMBER
                    } else {
                        TEXT_SECONDARY
                    }),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled(" Acceptances: ", muted_style()),
                freeze_pill,
                Span::styled(
                    status
                        .card
                        .freeze_reason
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default(),
                    Style::default().fg(SEM_CRIMSON),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled(" Attestations: ", muted_style()),
                Span::styled(
                    format!("{} recorded", status.attestations.len()),
                    Style::default().fg(SEM_VIOLET),
                ),
                Span::styled("  │  Legs: ", muted_style()),
                Span::styled(
                    format!(
                        "{} active / {} waiting",
                        status.active_legs, status.waiting_legs
                    ),
                    secondary_style(),
                ),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_owner_controls(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let block = card_block(
        Line::from(vec![Span::styled(
            " INTERACTIVE OWNER CONTROLS ",
            Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
        )]),
        false,
        app.anim.flash_intensity("controls"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (lease_s, paused, stop_present) = app
        .snapshot
        .status
        .as_ref()
        .map(|s| {
            let l = match s.controls.lease_remaining_secs {
                Some(rem) if rem > 0 => format_duration_short(Duration::seconds(rem)),
                Some(_) => "expired".to_string(),
                None => "none".to_string(),
            };
            (l, s.controls.paused, s.controls.stop_file_present)
        })
        .unwrap_or_else(|| ("none".to_string(), false, false));

    let compact = inner.width < 46;
    let lines = if compact {
        vec![
            Line::from(vec![
                Span::raw(" "),
                pill("L", SEM_EMERALD),
                Span::styled(
                    format!(" Lease +12h ({lease_s})"),
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]),
            Line::from(vec![
                Span::raw(" "),
                pill("P", SEM_AMBER),
                Span::styled(
                    if paused {
                        " Resume (PAUSED)"
                    } else {
                        " Pause (ACTIVE)"
                    },
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]),
            Line::from(vec![
                Span::raw(" "),
                pill("S", SEM_CRIMSON),
                Span::styled(
                    if stop_present {
                        " Clear STOP (ACTIVE!)"
                    } else {
                        " Engage STOP (modal)"
                    },
                    Style::default().fg(if stop_present {
                        SEM_CRIMSON
                    } else {
                        TEXT_PRIMARY
                    }),
                ),
            ]),
            Line::from(vec![
                Span::raw(" "),
                soft_pill("r", ACCENT_CYAN),
                Span::styled(" Refresh from ledger", secondary_style()),
            ]),
        ]
    } else {
        vec![
            Line::from(vec![
                Span::raw(" "),
                pill("L", SEM_EMERALD),
                Span::styled(
                    format!(" Extend Lease +12h   (current: {lease_s})"),
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]),
            Line::from(vec![
                Span::raw(" "),
                pill("P", SEM_AMBER),
                Span::styled(
                    if paused {
                        " Resume Dispatching  (currently PAUSED)"
                    } else {
                        " Pause Dispatching   (currently ACTIVE)"
                    },
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]),
            Line::from(vec![
                Span::raw(" "),
                pill("S", SEM_CRIMSON),
                Span::styled(
                    if stop_present {
                        " Clear STOP File     (STOP ENGAGED!)"
                    } else {
                        " Engage STOP File    (opens safety modal)"
                    },
                    Style::default().fg(if stop_present {
                        SEM_CRIMSON
                    } else {
                        TEXT_PRIMARY
                    }),
                ),
            ]),
            Line::from(vec![
                Span::raw(" "),
                soft_pill("r", ACCENT_CYAN),
                Span::styled(" Refresh Snapshot from Ledger Now", secondary_style()),
            ]),
        ]
    };

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_doctor_grid(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let yes_cnt = app
        .snapshot
        .doctor_rows
        .iter()
        .filter(|r| r.claude == "yes" || r.codex == "yes" || r.agy == "yes")
        .count();
    let block = card_block(
        Line::from(vec![
            Span::styled(
                " HX DOCTOR MATRIX (D-01..D-25) ",
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            soft_pill(
                format!("{yes_cnt}/{} CHECKED", app.snapshot.doctor_rows.len()),
                SEM_EMERALD,
            ),
            Span::styled("  j/k Scroll ", muted_style()),
        ]),
        true,
        0.0,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = vec![Line::from(vec![Span::styled(
        " ITEM  │ CLAUDE   │ CODEX    │ AGY      │ DESCRIPTION",
        Style::default()
            .fg(TEXT_SECONDARY)
            .add_modifier(Modifier::BOLD),
    )])];

    let visible = inner.height.saturating_sub(1).max(1) as usize;
    let desc_w = inner.width.saturating_sub(44).max(12) as usize;

    for row in app
        .snapshot
        .doctor_rows
        .iter()
        .skip(app.doctor_scroll)
        .take(visible)
    {
        let id_color = if row.blocking_m1 {
            ACCENT_CYAN
        } else {
            SEM_VIOLET
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {:<5} │ ", row.id),
                Style::default().fg(id_color).add_modifier(Modifier::BOLD),
            ),
            doctor_cell(&row.claude),
            Span::styled(" │ ", muted_style()),
            doctor_cell(&row.codex),
            Span::styled(" │ ", muted_style()),
            doctor_cell(&row.agy),
            Span::styled(" │ ", muted_style()),
            Span::styled(
                truncate_ellipsis(&row.summary, desc_w),
                Style::default().fg(TEXT_PRIMARY),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn doctor_cell(ans: &str) -> Span<'static> {
    match ans {
        "yes" => Span::styled(
            "  YES   ",
            Style::default()
                .bg(SEM_EMERALD)
                .fg(crate::theme::INK_DARK)
                .add_modifier(Modifier::BOLD),
        ),
        "no" => Span::styled(
            "   NO   ",
            Style::default()
                .bg(SEM_CRIMSON)
                .fg(crate::theme::INK_DARK)
                .add_modifier(Modifier::BOLD),
        ),
        "unknown" => Span::styled(
            "UNKNOWN ",
            Style::default()
                .bg(SEM_GOLD)
                .fg(crate::theme::INK_DARK)
                .add_modifier(Modifier::BOLD),
        ),
        _ => Span::styled("   —    ", Style::default().fg(TEXT_MUTED)),
    }
}
