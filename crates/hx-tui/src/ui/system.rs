//! `[6] System` — Bench Queue Metrics, Interactive Owner Controls, Multi-Account Subscription Pools
//! (`j/k` select, `[/]` ±5% cap, `Space` toggle, `+/-` fleet dial), Smart Routing Rules, and
//! `hx doctor` D-01..D-25 Matrix.

use chrono::Duration;
use hx_bench::morning::format_duration_short;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{App, ClickTarget};
use crate::data::format_routing_rule_target;
use crate::theme::{
    card_block, muted_style, pill, precision_bar_spans, secondary_style, selected_style, soft_pill,
    truncate_ellipsis, ACCENT_CYAN, SEM_AMBER, SEM_CRIMSON, SEM_EMERALD, SEM_GOLD, SEM_VIOLET,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let (top_h, pools_h, min_doc) = if area.height >= 28 {
        (7, 10, 9)
    } else if area.height >= 18 {
        (6, 8, 5)
    } else {
        (3, 3, 2)
    };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_h),
            Constraint::Length(pools_h),
            Constraint::Min(min_doc),
        ])
        .split(area);

    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(rows[0]);

    render_bench_metrics(frame, app, top_cols[0]);
    render_owner_controls(frame, app, top_cols[1]);

    let mid_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(rows[1]);
    render_subscription_pools(frame, app, mid_cols[0]);
    render_smart_routing(frame, app, mid_cols[1]);

    app.system_doctor_rect = Some(rows[2]);
    render_doctor_grid(frame, app, rows[2]);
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

fn render_subscription_pools(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let active_legs = app
        .snapshot
        .status
        .as_ref()
        .map(|s| s.active_legs)
        .unwrap_or(0);
    let max_legs = app.snapshot.fleet_config.max_total_legs;
    let wide_title = area.width >= 66;

    let mut title_spans = vec![
        Span::styled(
            " SUBSCRIPTION POOLS ",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        soft_pill(format!("FLEET {active_legs}/{max_legs}"), SEM_EMERALD),
        Span::raw(" "),
    ];
    if wide_title {
        title_spans.push(Span::styled(
            "[/] ±5% • Spc On/Off • +/- Fleet ",
            muted_style(),
        ));
    }

    let block = card_block(
        Line::from(title_spans),
        true,
        app.anim.flash_intensity("pools"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.snapshot.slots.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No subscription slots configured.",
                muted_style(),
            ))),
            inner,
        );
        return;
    }

    let total = app.snapshot.slots.len();
    let reserve_hint = inner.height >= 5;
    let visible = inner
        .height
        .saturating_sub(if reserve_hint { 1 } else { 0 })
        .max(1) as usize;
    let start = app
        .slot_idx
        .saturating_sub(visible / 2)
        .min(total.saturating_sub(visible));

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut y = inner.y;
    let show_extra = inner.width >= 60;

    for (rel_idx, st) in app
        .snapshot
        .slots
        .iter()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let abs_idx = start + rel_idx;
        let is_sel = abs_idx == app.slot_idx;
        let used = app
            .anim
            .spring_value(&format!("slot_used:{}", st.slot.slot_id), st.used_fraction);
        let share = app.anim.spring_value(
            &format!("slot_share:{}", st.slot.slot_id),
            st.slot.share_pct / 100.0,
        );
        let fill = if !st.slot.enabled {
            TEXT_MUTED
        } else if used >= share {
            SEM_CRIMSON
        } else if used >= (share - 0.14).max(0.0) {
            SEM_AMBER
        } else {
            SEM_EMERALD
        };

        let prefix = if is_sel { "▸ " } else { "  " };
        let id_str = format!("{:<10} ", truncate_ellipsis(&st.slot.slot_id, 10));
        let bar_w = if show_extra {
            inner.width.saturating_sub(42).clamp(8, 20) as usize
        } else {
            inner.width.saturating_sub(28).clamp(5, 16) as usize
        };

        let mut row_spans = vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(if is_sel { ACCENT_CYAN } else { TEXT_MUTED })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                id_str,
                if is_sel {
                    selected_style()
                } else if st.slot.enabled {
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD)
                } else {
                    muted_style()
                },
            ),
        ];
        row_spans.extend(precision_bar_spans(
            used,
            bar_w,
            fill,
            Some(share),
            SEM_GOLD,
        ));
        row_spans.push(Span::styled(
            format!(" {:>3.0}% ", share * 100.0),
            Style::default()
                .fg(if is_sel { SEM_GOLD } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ));
        row_spans.push(if st.slot.enabled {
            soft_pill("ON", SEM_EMERALD)
        } else {
            pill("OFF", SEM_CRIMSON)
        });
        if show_extra {
            row_spans.push(Span::styled(
                format!("  u:{:>2.0}% hd:{:.2}", used * 100.0, st.headroom_score),
                secondary_style(),
            ));
        }

        lines.push(Line::from(row_spans));
        if y < inner.y + inner.height {
            app.hitboxes.push((
                Rect::new(inner.x, y, inner.width, 1),
                ClickTarget::SlotRow(abs_idx),
            ));
            y += 1;
        }
    }

    if reserve_hint && lines.len() < inner.height as usize {
        let hint = if inner.width < 52 {
            " [/] ±5% • Spc On/Off • +/- Fleet"
        } else {
            " j/k Slot • [/] Cap ±5% • Spc On/Off • +/- Fleet"
        };
        lines.push(Line::from(Span::styled(hint, muted_style())));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_smart_routing(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let auto_bal = app.snapshot.fleet_config.auto_balance;
    let block = card_block(
        Line::from(vec![
            Span::styled(
                " SMART ROUTING ",
                Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
            ),
            if auto_bal {
                soft_pill("AUTO", SEM_EMERALD)
            } else {
                soft_pill("MANUAL", SEM_AMBER)
            },
            Span::raw(" "),
        ]),
        false,
        app.anim.flash_intensity("pools"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = vec![Line::from(vec![
        Span::raw(" "),
        soft_pill("Usage Auto-Balance (default)", ACCENT_CYAN),
    ])];

    if app.snapshot.routing_rules.is_empty() {
        lines.push(Line::from(Span::styled(
            " No explicit rules (100% auto-balance)",
            muted_style(),
        )));
    } else {
        let narrow = inner.width < 38;
        let max_rules = inner.height.saturating_sub(1).max(1) as usize;
        for rule in app.snapshot.routing_rules.iter().take(max_rules) {
            let target = format_routing_rule_target(rule);
            let fb_color = if rule.fallback.as_str() == "wait" {
                SEM_AMBER
            } else {
                TEXT_SECONDARY
            };
            if narrow {
                let text = format!(
                    "▸ {}→{} [{}]",
                    rule.question_kind,
                    target,
                    rule.fallback.as_str()
                );
                lines.push(Line::from(Span::styled(
                    truncate_ellipsis(&text, inner.width as usize),
                    Style::default().fg(if rule.enabled {
                        TEXT_PRIMARY
                    } else {
                        TEXT_MUTED
                    }),
                )));
            } else {
                lines.push(Line::from(vec![
                    Span::styled(" ▸ ", Style::default().fg(ACCENT_CYAN)),
                    Span::styled(
                        rule.question_kind.clone(),
                        Style::default()
                            .fg(ACCENT_CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" -> ", muted_style()),
                    Span::styled(
                        target,
                        Style::default()
                            .fg(SEM_EMERALD)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" [{}]", rule.fallback.as_str()),
                        Style::default().fg(fb_color),
                    ),
                ]));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_doctor_grid(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let yes_cnt = app
        .snapshot
        .doctor_rows
        .iter()
        .filter(|r| r.claude == "yes" || r.codex == "yes" || r.agy == "yes")
        .count();
    let scroll_hint = if area.width < 92 {
        " J/K "
    } else {
        "  J/K/PgDn Scroll "
    };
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
            Span::styled(scroll_hint, muted_style()),
        ]),
        false,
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
