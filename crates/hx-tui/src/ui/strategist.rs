//! `[4] Strategist` (`hx talk` Persistent Partner):
//! - Pinned emerald-bordered `LEDGER TRUTH (PROGRAM-GENERATED; IMMUTABLE)` banner from `build_hard_ledger_header`
//! - Controls strip (`enabled` / `mode` / `strategist_share` gauge / `unsteered lane`)
//! - Scrollable conversation timeline with Owner vs Strategist bubbles, `[id]` citation chips, inline staged proposals
//! - Interactive composer (`i`, `Enter`, `Esc`, `[m]`, `[e]`, `[R]`)

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;
use serde_json::Value;

use crate::app::{App, InputMode};
use crate::theme::{
    accent_card_block, card_block, muted_style, pill, precision_bar_spans, secondary_style,
    soft_pill, styled_citation_spans, tail_window, truncate_ellipsis, ACCENT_CYAN, SEM_AMBER,
    SEM_CRIMSON, SEM_EMERALD, SEM_GOLD, SEM_VIOLET, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let header_h = if area.height >= 26 {
        5
    } else if area.height >= 14 {
        4
    } else {
        3
    };
    let min_timeline = if area.height < 14 { 2 } else { 6 };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h), // Pinned Immutable LEDGER TRUTH Banner + Controls
            Constraint::Min(min_timeline), // Conversation Timeline + Inline Staged Proposals
            Constraint::Length(3),        // Composer Bar
        ])
        .split(area);

    render_hard_ledger_banner(frame, app, rows[0]);
    render_timeline(frame, app, rows[1]);
    render_composer(frame, app, rows[2]);
}

fn render_hard_ledger_banner(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let block = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("LEDGER TRUTH", SEM_EMERALD),
            Span::styled(
                " (PROGRAM-GENERATED; IMMUTABLE — D64) ",
                Style::default()
                    .fg(SEM_EMERALD)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        SEM_EMERALD,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(ref hdr) = app.snapshot.hard_header {
        let compact = inner.width < 100;
        let freeze_pill = if hdr.judge_frozen {
            pill("FROZEN", SEM_CRIMSON)
        } else {
            soft_pill("UNFROZEN", SEM_EMERALD)
        };

        if compact {
            let base_short = hdr.confirmed_base.as_deref().unwrap_or("none").to_string();
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {} ", hdr.goal_id),
                    Style::default()
                        .fg(ACCENT_CYAN)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("│ Base:", muted_style()),
                Span::styled(base_short, Style::default().fg(TEXT_PRIMARY)),
                Span::styled(" │ Prov:", muted_style()),
                Span::styled(
                    format!("{}", hdr.provisional_pieces),
                    Style::default().fg(SEM_VIOLET),
                ),
                Span::styled(" │ Rel:", muted_style()),
                Span::styled(hdr.relation_state.clone(), Style::default().fg(SEM_EMERALD)),
                Span::raw(" "),
                freeze_pill,
            ]));

            let share_ratio = app.anim.spring_value("strategist_share", 0.0);
            let bar_w = inner.width.saturating_sub(54).clamp(4, 14) as usize;
            let mut ctrl = vec![
                Span::raw(" "),
                if app.snapshot.strategist_enabled {
                    pill("ON", SEM_EMERALD)
                } else {
                    pill("OFF", SEM_CRIMSON)
                },
                Span::raw(" "),
                soft_pill(
                    app.snapshot.strategist_mode.as_str().to_uppercase(),
                    SEM_VIOLET,
                ),
            ];
            if app.snapshot.strategist_unsteered_lane.is_some() {
                ctrl.push(Span::raw(" "));
                ctrl.push(soft_pill("UNSTEERED", SEM_GOLD));
            }
            ctrl.push(Span::styled(" ", muted_style()));
            ctrl.extend(precision_bar_spans(
                share_ratio,
                bar_w,
                if share_ratio > 0.85 {
                    SEM_AMBER
                } else {
                    ACCENT_CYAN
                },
                None,
                SEM_GOLD,
            ));
            ctrl.push(Span::styled(
                format!(
                    " {:.3}/{:.2}",
                    hdr.strategist_share_used, hdr.strategist_share_limit
                ),
                secondary_style(),
            ));
            lines.push(Line::from(ctrl));
        } else {
            let base_s = match (&hdr.confirmed_base, hdr.base_owner_confirmed) {
                (Some(b), true) => format!("{b} (owner-confirmed)"),
                (Some(b), false) => b.clone(),
                (None, _) => "none".to_string(),
            };
            let rel_s = match hdr.relation_points {
                Some(pts) => format!("{} ({pts} pts)", hdr.relation_state),
                None => hdr.relation_state.clone(),
            };
            let audit_s = match hdr.audit_uses_max {
                Some(max) => format!("{}/{max}", hdr.audit_uses),
                None => format!("{}", hdr.audit_uses),
            };
            lines.push(Line::from(vec![
                Span::styled(" Goal: ", muted_style()),
                Span::styled(
                    hdr.goal_id.clone(),
                    Style::default()
                        .fg(ACCENT_CYAN)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  │  Base: ", muted_style()),
                Span::styled(base_s, Style::default().fg(TEXT_PRIMARY)),
                Span::styled("  │  Prov: ", muted_style()),
                Span::styled(
                    format!("{}", hdr.provisional_pieces),
                    Style::default().fg(SEM_VIOLET),
                ),
                Span::styled("  │  Rel: ", muted_style()),
                Span::styled(rel_s, Style::default().fg(SEM_EMERALD)),
                Span::styled("  │  Audit: ", muted_style()),
                Span::styled(audit_s, secondary_style()),
                Span::raw("  "),
                freeze_pill,
            ]));

            // Strategist controls & budget share gauge
            let share_ratio = app.anim.spring_value("strategist_share", 0.0);
            let bar_w = inner.width.saturating_sub(68).clamp(6, 18) as usize;
            let mut ctrl = vec![
                Span::raw(" "),
                if app.snapshot.strategist_enabled {
                    pill("ENABLED", SEM_EMERALD)
                } else {
                    pill("DISABLED", SEM_CRIMSON)
                },
                Span::raw(" "),
                soft_pill(
                    format!(
                        "MODE: {}",
                        app.snapshot.strategist_mode.as_str().to_uppercase()
                    ),
                    SEM_VIOLET,
                ),
            ];
            if app.snapshot.strategist_unsteered_lane.is_some() {
                ctrl.push(Span::raw(" "));
                ctrl.push(soft_pill("UNSTEERED LANE PROTECTED", SEM_GOLD));
            }
            ctrl.push(Span::styled("  Share: ", muted_style()));
            ctrl.extend(precision_bar_spans(
                share_ratio,
                bar_w,
                if share_ratio > 0.85 {
                    SEM_AMBER
                } else {
                    ACCENT_CYAN
                },
                None,
                SEM_GOLD,
            ));
            ctrl.push(Span::styled(
                format!(
                    " {:.3}/{:.2}",
                    hdr.strategist_share_used, hdr.strategist_share_limit
                ),
                secondary_style(),
            ));
            lines.push(Line::from(ctrl));
        }

        if inner.height >= 3 {
            lines.push(Line::from(vec![
                Span::styled(" Controls: ", muted_style()),
                soft_pill("i", ACCENT_CYAN),
                Span::styled(" Talk  ", secondary_style()),
                soft_pill("m", SEM_VIOLET),
                Span::styled(" propose/file  ", secondary_style()),
                soft_pill("e", SEM_EMERALD),
                Span::styled(" On/Off  ", secondary_style()),
                soft_pill("R", SEM_GOLD),
                Span::styled(" Reset NB", secondary_style()),
            ]));
        }
    } else {
        lines.push(Line::from(Span::styled(
            " No goal charter recorded. Run `hx goal new --from-pack` to initialize a goal.",
            muted_style(),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_timeline(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let split = if area.width >= 100 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(68), Constraint::Percentage(32)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
            .split(area)
    };

    // Left: Scrollable Owner <-> Strategist conversation timeline
    let chat_block = card_block(
        Line::from(vec![
            Span::styled(
                " STRATEGIST TIMELINE (hx talk) ",
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("offline stub-safe ", muted_style()),
        ]),
        matches!(app.input_mode, InputMode::StrategistCompose { .. }),
        app.anim.flash_intensity("strategist"),
    );
    let chat_inner = chat_block.inner(split[0]);
    frame.render_widget(chat_block, split[0]);

    let bubbles = app.combined_strategist_bubbles();
    let mut lines: Vec<Line<'static>> = Vec::new();
    if bubbles.is_empty() {
        lines.push(Line::from(Span::styled(
            " No strategist turns yet. Press [i] to ask the persistent strategist about ledger discoveries.",
            muted_style(),
        )));
    } else {
        for b in &bubbles {
            let is_owner = b.role == "owner";
            let role_badge = if is_owner {
                pill("OWNER", ACCENT_CYAN)
            } else {
                pill("STRATEGIST", SEM_VIOLET)
            };
            let run_tag = b
                .run_id
                .as_deref()
                .map(|r| format!(" {r}"))
                .unwrap_or_default();
            lines.push(Line::from(vec![
                Span::raw(" "),
                role_badge,
                Span::styled(run_tag, muted_style()),
            ]));
            for body_line in b.text.lines() {
                let style = if is_owner {
                    Style::default().fg(TEXT_PRIMARY)
                } else {
                    Style::default().fg(TEXT_SECONDARY)
                };
                lines.push(Line::from(styled_citation_spans(
                    &format!("   {body_line}"),
                    style,
                )));
            }
            if !b.cited_ids.is_empty() {
                let mut chip_spans = vec![Span::styled("   Cited: ", muted_style())];
                for cid in &b.cited_ids {
                    chip_spans.push(soft_pill(format!("[{cid}]"), ACCENT_CYAN));
                    chip_spans.push(Span::raw(" "));
                }
                lines.push(Line::from(chip_spans));
            }
            lines.push(Line::from(""));
        }
    }

    let chat_w = chat_inner.width.max(1) as usize;
    let total_wrapped_lines: usize = lines
        .iter()
        .map(|l| {
            let char_len: usize = l.spans.iter().map(|s| s.content.chars().count()).sum();
            char_len.div_ceil(chat_w).max(1)
        })
        .sum();
    let max_scroll = total_wrapped_lines
        .saturating_sub(chat_inner.height as usize)
        .min(u16::MAX as usize) as u16;
    app.strategist_max_scroll = max_scroll;
    if app.strategist_follow_bottom {
        app.strategist_scroll = max_scroll;
    } else {
        app.strategist_scroll = app.strategist_scroll.min(max_scroll);
    }

    frame.render_widget(
        Paragraph::new(lines)
            .scroll((app.strategist_scroll, 0))
            .wrap(Wrap { trim: false }),
        chat_inner,
    );

    // Right: Inline Staged Proposals & Latest Ledger Notebook
    let side_title = if split[1].width < 36 {
        format!(
            " PROPOSALS ({}) & NB ",
            app.snapshot.waiting_proposals.len()
        )
    } else {
        format!(
            " STAGED PROPOSALS ({}) & NOTEBOOK ",
            app.snapshot.waiting_proposals.len()
        )
    };
    let side_block = card_block(
        Line::from(vec![Span::styled(
            side_title,
            Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
        )]),
        false,
        app.anim.flash_intensity("strategist"),
    );
    let side_inner = side_block.inner(split[1]);
    frame.render_widget(side_block, split[1]);

    let mut side_lines: Vec<Line<'static>> = Vec::new();
    if app.snapshot.waiting_proposals.is_empty() {
        side_lines.push(Line::from(Span::styled(
            " No waiting proposals.",
            muted_style(),
        )));
    } else {
        for p in app.snapshot.waiting_proposals.iter().take(4) {
            let stmt = p
                .payload
                .get("statement")
                .and_then(Value::as_str)
                .or(p.question.as_deref())
                .unwrap_or("");
            side_lines.push(Line::from(vec![
                Span::raw(" "),
                soft_pill(&p.id, SEM_VIOLET),
                Span::styled(format!(" {} ", p.action), Style::default().fg(ACCENT_CYAN)),
            ]));
            side_lines.push(Line::from(Span::styled(
                format!(
                    "  {}",
                    truncate_ellipsis(stmt, side_inner.width.saturating_sub(4) as usize)
                ),
                Style::default().fg(TEXT_PRIMARY),
            )));
        }
        side_lines.push(Line::from(Span::styled(
            " Review & accept in [3] Decisions",
            Style::default().fg(ACCENT_CYAN),
        )));
    }

    side_lines.push(Line::from(""));
    side_lines.push(Line::from(Span::styled(
        " Anchored Notebook:",
        Style::default()
            .fg(SEM_EMERALD)
            .add_modifier(Modifier::BOLD),
    )));
    if let Some(ref nb) = app.snapshot.strategist_notebook {
        for nl in nb.lines().take(10) {
            side_lines.push(Line::from(styled_citation_spans(
                &format!(" {nl}"),
                secondary_style(),
            )));
        }
    } else {
        side_lines.push(Line::from(Span::styled(
            " (no notebook stored yet)",
            muted_style(),
        )));
    }

    frame.render_widget(
        Paragraph::new(side_lines).wrap(Wrap { trim: false }),
        side_inner,
    );
}

fn render_composer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let default_hint = if app.demo_mode {
        "Press [i] to talk to strategist (tip: ask it to 'propose a follow-up')"
    } else {
        "Stub strategist disabled on real HX_HOME — run `hx talk` in your terminal"
    };
    let (focused, text, title_badge) = match &app.input_mode {
        InputMode::StrategistCompose { input } => {
            (true, input.as_str(), pill("INSERT", ACCENT_CYAN))
        }
        _ => (false, default_hint, soft_pill("NORMAL", TEXT_SECONDARY)),
    };

    let block = card_block(
        Line::from(vec![
            Span::raw(" "),
            title_badge,
            Span::styled(" MESSAGE STRATEGIST ", secondary_style()),
        ]),
        focused,
        0.0,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let line = if focused {
        let visible_input = tail_window(text, inner.width.saturating_sub(5) as usize);
        Line::from(vec![
            Span::styled(
                " > ",
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(visible_input, Style::default().fg(TEXT_PRIMARY)),
            Span::styled("█", Style::default().fg(ACCENT_CYAN)),
        ])
    } else {
        let hint = truncate_ellipsis(text, inner.width.saturating_sub(2) as usize);
        Line::from(Span::styled(format!(" {hint}"), muted_style()))
    };

    frame.render_widget(Paragraph::new(line), inner);
}
