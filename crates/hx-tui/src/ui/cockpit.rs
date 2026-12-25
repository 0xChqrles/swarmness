//! `[1] Cockpit` — Mission Control Overview:
//! - Left: Champion & Stack Telemetry (piece Δ ± SE bars + gain sparkline) + Chance & Release Meter (D39)
//! - Center: Live Curated Team Feed (embargo count shield, gold unsteered surprises)
//! - Right: 3-Family Quota Pacing (5h & weekly bars with reserve tick `│`) + Needs Your Decision card

use hx_adapters::quota::DEFAULT_RESERVE_Q;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{item_has_surprise, App, ClickTarget};
use crate::theme::{
    card_block, muted_style, pill, precision_bar_spans, secondary_style, selected_style, soft_pill,
    sparkline_string, state_pill, take_chars, truncate_ellipsis, ACCENT_CYAN, INK_DARK, SEM_AMBER,
    SEM_CRIMSON, SEM_EMERALD, SEM_GOLD, SEM_VIOLET, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let cols = if area.width >= 110 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(32),
                Constraint::Percentage(38),
                Constraint::Percentage(30),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(34),
                Constraint::Percentage(34),
                Constraint::Percentage(32),
            ])
            .split(area)
    };

    // Left column: Champion & Stack + Chance & Release Meter
    let left_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(cols[0]);
    render_champion_and_stack(frame, app, left_split[0]);
    render_chance_meter(frame, app, left_split[1]);

    // Center column: Live Curated Team Feed
    render_cockpit_feed(frame, app, cols[1]);

    // Right column: 3-Family Quota Pacing + Needs Your Decision
    let right_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(cols[2]);
    render_quota_pacing(frame, app, right_split[0]);
    render_needs_decision(frame, app, right_split[1]);
}

fn render_champion_and_stack(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let flash = app.anim.flash_intensity("cockpit");
    let block = card_block(
        Line::from(vec![Span::styled(
            " CHAMPION & STACK ",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        )]),
        false,
        flash,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(ref status) = app.snapshot.status {
        if let Some(ref champ) = status.champion {
            let hash_len = if inner.width < 32 { 7 } else { 10 };
            let short_commit = take_chars(&champ.commit_hash, hash_len);
            let cal_pill = if champ.calibrated {
                pill("CALIBRATED", SEM_EMERALD)
            } else {
                pill("UNCALIBRATED", SEM_AMBER)
            };
            if inner.width < 34 {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!(" {} ", champ.base_id),
                        Style::default()
                            .fg(TEXT_PRIMARY)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{short_commit} "), Style::default().fg(ACCENT_CYAN)),
                    Span::styled(format!("({})", champ.lineage), secondary_style()),
                ]));
                lines.push(Line::from(vec![Span::raw(" "), cal_pill]));
            } else {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!(" {} ", champ.base_id),
                        Style::default()
                            .fg(TEXT_PRIMARY)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{short_commit} "), Style::default().fg(ACCENT_CYAN)),
                    Span::styled(format!("({}) ", champ.lineage), secondary_style()),
                    cal_pill,
                ]));
            }
        } else {
            lines.push(Line::from(Span::styled(
                " No champion base recorded yet",
                muted_style(),
            )));
        }

        // Gain trajectory sparkline
        let spark = sparkline_string(&app.snapshot.gain_trajectory);
        let total_gain: f64 = status.stack.iter().filter_map(|p| p.value).sum();
        lines.push(Line::from(vec![
            Span::styled(" Trajectory ", muted_style()),
            Span::styled(spark, Style::default().fg(SEM_EMERALD)),
            Span::styled(
                format!("  Σ {:+.2}", total_gain),
                Style::default()
                    .fg(SEM_EMERALD)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(""));

        let bar_w = inner.width.saturating_sub(26).clamp(6, 16) as usize;
        if status.stack.is_empty() {
            lines.push(Line::from(Span::styled(" Stack empty", muted_style())));
        } else {
            for p in &status.stack {
                let val = p.value.unwrap_or(0.0);
                let se = p.se.unwrap_or(0.0);
                let anim_norm = app.anim.spring_value(&format!("stack:{}", p.id), 0.5);
                let fill = match p.state.as_str() {
                    "confirmed" => SEM_EMERALD,
                    "provisional" => SEM_VIOLET,
                    _ => ACCENT_CYAN,
                };
                let mut row_spans = vec![Span::styled(
                    format!(" {:<3} ", p.id),
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                )];
                row_spans.extend(precision_bar_spans(anim_norm, bar_w, fill, None, SEM_GOLD));
                row_spans.push(Span::styled(
                    format!(" {:+.2}±{:.2}", val, se),
                    Style::default().fg(fill),
                ));
                lines.push(Line::from(row_spans));
                if inner.height >= 12 {
                    lines.push(Line::from(vec![
                        Span::raw("     "),
                        Span::styled(
                            truncate_ellipsis(&p.switch, inner.width.saturating_sub(16) as usize),
                            muted_style(),
                        ),
                        Span::raw(" "),
                        state_pill(&p.state),
                    ]));
                }
            }
        }
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_chance_meter(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let block = card_block(
        Line::from(vec![Span::styled(
            " CHANCE & RELEASE (D39) ",
            Style::default()
                .fg(SEM_EMERALD)
                .add_modifier(Modifier::BOLD),
        )]),
        false,
        app.anim.flash_intensity("cockpit"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(ch) = app.snapshot.status.as_ref().and_then(|s| s.chance.as_ref()) {
        let animated_p = app.anim.spring_value("chance", ch.p_now);
        let color = if animated_p >= 0.80 {
            SEM_EMERALD
        } else if animated_p >= 0.55 {
            SEM_GOLD
        } else {
            SEM_AMBER
        };
        let bar_w = inner.width.saturating_sub(16).clamp(6, 28) as usize;
        let mut bar_spans = vec![Span::styled(" P(now) ", muted_style())];
        bar_spans.extend(precision_bar_spans(
            animated_p,
            bar_w,
            color,
            Some(0.80),
            TEXT_PRIMARY,
        ));
        bar_spans.push(Span::styled(
            format!(" {:>5.1}%", animated_p * 100.0),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::from(bar_spans));

        let pm = ch
            .pass_mark
            .map(|m| format!("{m:.1}"))
            .unwrap_or_else(|| "—".to_string());
        if inner.width < 34 {
            lines.push(Line::from(vec![
                Span::styled(" Mark:", muted_style()),
                Span::styled(pm, Style::default().fg(TEXT_PRIMARY)),
                Span::styled(" │ Tgt:", muted_style()),
                Span::styled("80%", Style::default().fg(ACCENT_CYAN)),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled(" Pass Mark: ", muted_style()),
                Span::styled(pm, Style::default().fg(TEXT_PRIMARY)),
                Span::styled("  │  Target: ", muted_style()),
                Span::styled("80%", Style::default().fg(ACCENT_CYAN)),
            ]));
        }

        if let Some((ref rec, ref reason)) = app.snapshot.d39_recommendation {
            let rec_color = match rec.to_ascii_lowercase().as_str() {
                "release" => SEM_EMERALD,
                "wait" => SEM_VIOLET,
                "never" => SEM_CRIMSON,
                _ => SEM_AMBER,
            };
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::raw(" "),
                pill(format!("D39: {}", rec.to_uppercase()), rec_color),
                Span::raw(" "),
                Span::styled(
                    truncate_ellipsis(reason, inner.width.saturating_sub(16) as usize),
                    secondary_style(),
                ),
            ]));
        }
    } else {
        lines.push(Line::from(Span::styled(
            " No release chance computed yet (run hx chance)",
            muted_style(),
        )));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_cockpit_feed(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let withheld = app.snapshot.team_feed.withheld_embargoed;
    let narrow = area.width < 42;
    let mut title_spans = vec![Span::styled(
        if narrow {
            " FEED "
        } else {
            " LIVE CURATED TEAM FEED "
        },
        Style::default()
            .fg(ACCENT_CYAN)
            .add_modifier(Modifier::BOLD),
    )];
    if withheld > 0 {
        let label = if narrow {
            format!("EMB:{withheld}")
        } else {
            format!("EMBARGOED: {withheld} HIDDEN")
        };
        title_spans.push(pill(label, SEM_GOLD));
        title_spans.push(Span::raw(" "));
    }

    let block = card_block(
        Line::from(title_spans),
        true,
        app.anim.flash_intensity("cockpit"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let items: Vec<_> = app.snapshot.team_feed.items.iter().rev().collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No unembargoed team feed items yet.",
                muted_style(),
            ))),
            inner,
        );
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_rows = (inner.height as usize).max(1);
    let start = app
        .cockpit_feed_idx
        .saturating_sub(max_rows / 2)
        .min(items.len().saturating_sub(max_rows));
    let mut y_cursor = inner.y;

    for (rel_idx, item) in items.iter().skip(start).take(max_rows).enumerate() {
        let abs_idx = start + rel_idx;
        let is_sel = abs_idx == app.cockpit_feed_idx;
        let is_surprise = item_has_surprise(item);
        let tag = if is_surprise {
            pill("UNSTEERED", SEM_GOLD)
        } else {
            match item.kind.as_str() {
                "verdict" => soft_pill("VERDICT", SEM_EMERALD),
                "base_promoted" => pill("PROMOTED", SEM_EMERALD),
                "proposal_waiting" => soft_pill("PROPOSAL", SEM_VIOLET),
                "leg_outcome" => soft_pill("OUTCOME", ACCENT_CYAN),
                "card" => soft_pill("CARD", SEM_AMBER),
                other => soft_pill(other.to_uppercase(), TEXT_SECONDARY),
            }
        };

        let prefix = if is_sel { "▸ " } else { "  " };
        let summary_w = inner.width.saturating_sub(20).max(8) as usize;
        let summary_style = if is_sel {
            selected_style()
        } else if is_surprise {
            Style::default().fg(SEM_GOLD)
        } else {
            Style::default().fg(TEXT_PRIMARY)
        };

        lines.push(Line::from(vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(if is_sel { ACCENT_CYAN } else { TEXT_SECONDARY })
                    .add_modifier(Modifier::BOLD),
            ),
            tag,
            Span::styled(
                format!(" {} ", item.record_id),
                Style::default().fg(ACCENT_CYAN),
            ),
            Span::styled(truncate_ellipsis(&item.summary, summary_w), summary_style),
        ]));

        if y_cursor < inner.y + inner.height {
            app.hitboxes.push((
                Rect::new(inner.x, y_cursor, inner.width, 1),
                ClickTarget::CockpitFeedRow(abs_idx),
            ));
            y_cursor += 1;
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_quota_pacing(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let title = if area.width < 32 {
        " QUOTA "
    } else {
        " SUBSCRIPTION QUOTA PACING "
    };
    let block = card_block(
        Line::from(vec![
            Span::styled(
                title,
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("│=Q ", muted_style()),
        ]),
        false,
        app.anim
            .flash_intensity("cockpit")
            .max(app.anim.flash_intensity("pools")),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let narrow = inner.width < 32;

    if !app.snapshot.slots.is_empty() {
        for st in &app.snapshot.slots {
            let used = app
                .anim
                .spring_value(&format!("slot_used:{}", st.slot.slot_id), st.used_fraction);
            let share_frac = app.anim.spring_value(
                &format!("slot_share:{}", st.slot.slot_id),
                st.slot.share_pct / 100.0,
            );
            let fill = if !st.slot.enabled {
                TEXT_MUTED
            } else if used >= share_frac {
                SEM_CRIMSON
            } else if used >= (share_frac - 0.14).max(0.0) {
                SEM_AMBER
            } else {
                SEM_EMERALD
            };

            if narrow {
                let bar_w = inner.width.saturating_sub(18).clamp(4, 16) as usize;
                let id_col = format!("{:<10} ", truncate_ellipsis(&st.slot.slot_id, 10));
                let pct_num = (used * 100.0).round().clamp(0.0, 100.0);
                let pct_txt = if pct_num >= 100.0 {
                    "100%".to_string()
                } else {
                    format!(" {:>2.0}%", pct_num)
                };
                let status_span = if st.slot.enabled {
                    Span::styled(
                        " ON",
                        Style::default()
                            .fg(SEM_EMERALD)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(
                        "OFF",
                        Style::default()
                            .bg(SEM_CRIMSON)
                            .fg(INK_DARK)
                            .add_modifier(Modifier::BOLD),
                    )
                };
                let mut row = vec![Span::styled(
                    id_col,
                    Style::default()
                        .fg(if st.slot.enabled {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        })
                        .add_modifier(Modifier::BOLD),
                )];
                row.extend(precision_bar_spans(
                    used,
                    bar_w,
                    fill,
                    Some(share_frac),
                    SEM_GOLD,
                ));
                row.push(Span::styled(pct_txt, Style::default().fg(fill)));
                row.push(status_span);
                lines.push(Line::from(row));
            } else {
                let bar_w = inner.width.saturating_sub(28).clamp(6, 16) as usize;
                let id_col = format!(" {:<10} ", truncate_ellipsis(&st.slot.slot_id, 10));
                let mut row = vec![Span::styled(
                    id_col,
                    Style::default()
                        .fg(if st.slot.enabled {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        })
                        .add_modifier(Modifier::BOLD),
                )];
                row.extend(precision_bar_spans(
                    used,
                    bar_w,
                    fill,
                    Some(share_frac),
                    SEM_GOLD,
                ));
                row.push(Span::styled(
                    format!(" {:>3.0}/{:<2.0}% ", used * 100.0, share_frac * 100.0),
                    Style::default().fg(fill),
                ));
                row.push(if st.slot.enabled {
                    soft_pill("ON", SEM_EMERALD)
                } else {
                    pill("OFF", SEM_CRIMSON)
                });
                lines.push(Line::from(row));
            }
        }
    } else if let Some(ref status) = app.snapshot.status {
        let reserve_threshold = 1.0 - DEFAULT_RESERVE_Q;
        let bar_w = inner.width.saturating_sub(22).clamp(6, 16) as usize;
        if status.quota.is_empty() {
            lines.push(Line::from(Span::styled(
                " No quota samples recorded yet.",
                muted_style(),
            )));
        } else {
            for q in &status.quota {
                let key = format!("quota:{}:{}", q.provider, q.window);
                let used = app.anim.spring_value(&key, q.used);
                let fill = if used >= reserve_threshold {
                    SEM_CRIMSON
                } else if used >= reserve_threshold - 0.14 {
                    SEM_AMBER
                } else {
                    SEM_EMERALD
                };
                let label = format!(" {:<6} {:<3} ", q.provider, short_win(&q.window));
                let mut row = vec![Span::styled(
                    label,
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                )];
                row.extend(precision_bar_spans(
                    used,
                    bar_w,
                    fill,
                    Some(reserve_threshold),
                    SEM_GOLD,
                ));
                row.push(Span::styled(
                    format!(" {:>3.0}%", used * 100.0),
                    Style::default().fg(fill),
                ));
                lines.push(Line::from(row));
            }
        }
    }

    // Compact footer: AUTO-BALANCE + rule count + FLEET: active/max
    let active_legs = app
        .snapshot
        .status
        .as_ref()
        .map(|s| s.active_legs)
        .unwrap_or(0);
    let max_legs = app.snapshot.fleet_config.max_total_legs;
    let rule_cnt = app
        .snapshot
        .routing_rules
        .iter()
        .filter(|r| r.enabled)
        .count();
    let mode_label = if app.snapshot.fleet_config.auto_balance {
        "AUTO-BALANCE"
    } else {
        "MANUAL"
    };

    if (lines.len() + 2) < inner.height as usize {
        lines.push(Line::from(""));
    }
    if inner.width < 34 {
        lines.push(Line::from(vec![
            soft_pill(mode_label, ACCENT_CYAN),
            Span::styled(format!(" {rule_cnt}r"), secondary_style()),
        ]));
        lines.push(Line::from(vec![
            Span::styled("FLEET: ", muted_style()),
            Span::styled(
                format!("{active_legs}/{max_legs}"),
                Style::default()
                    .fg(SEM_EMERALD)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::raw(" "),
            soft_pill(mode_label, ACCENT_CYAN),
            Span::styled(
                format!(
                    " {rule_cnt} rule{} │ ",
                    if rule_cnt == 1 { "" } else { "s" }
                ),
                secondary_style(),
            ),
            Span::styled("FLEET: ", muted_style()),
            Span::styled(
                format!("{active_legs}/{max_legs}"),
                Style::default()
                    .fg(SEM_EMERALD)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_needs_decision(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let props = app.snapshot.waiting_proposals.len();
    let approvals = app.snapshot.approvals.len();
    let pairs = app.snapshot.blind_pairs.len();
    let total = props + approvals + pairs;

    let accent = if total > 0 { SEM_VIOLET } else { SEM_EMERALD };
    let block = card_block(
        Line::from(vec![
            Span::styled(
                " NEEDS YOUR DECISION ",
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            if total > 0 {
                pill(format!("{total}"), SEM_VIOLET)
            } else {
                pill("CLEAR", SEM_EMERALD)
            },
            Span::raw(" "),
        ]),
        false,
        app.anim.flash_intensity("proposals"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.hitboxes.push((area, ClickTarget::CockpitDecisionCard));

    let mut lines = vec![
        Line::from(vec![
            Span::styled(" Proposals waiting:  ", secondary_style()),
            Span::styled(
                format!("{props}"),
                Style::default()
                    .fg(if props > 0 { SEM_VIOLET } else { TEXT_PRIMARY })
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Pending approvals:  ", secondary_style()),
            Span::styled(
                format!("{approvals}"),
                Style::default()
                    .fg(if approvals > 0 {
                        SEM_AMBER
                    } else {
                        TEXT_PRIMARY
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Blind A/B pairs:    ", secondary_style()),
            Span::styled(
                format!("{pairs}"),
                Style::default()
                    .fg(if pairs > 0 { ACCENT_CYAN } else { TEXT_PRIMARY })
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];

    if let Some(ref status) = app.snapshot.status {
        let alerts = status.needs_decision.len();
        if alerts > 0 {
            lines.push(Line::from(vec![
                Span::styled(" Ledger alerts:      ", secondary_style()),
                Span::styled(
                    format!("{alerts}"),
                    Style::default().fg(SEM_GOLD).add_modifier(Modifier::BOLD),
                ),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Press [d] or click to open Decisions →",
        Style::default().fg(ACCENT_CYAN),
    )));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn short_win(w: &str) -> &str {
    match w {
        "weekly" | "7d" => "7d",
        other => other,
    }
}
