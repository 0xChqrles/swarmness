//! `[5] Legs & Debrief` — Fleet Roster & Isolated 1-on-1 Debrief Studio (D63):
//! - Left: Fleet roster table with family pills (`Claude`/`GPT`/`Gemini`), state badges + live spinner
//!   for `running`, gold `UNSTEERED` shield badge, and verdict `Δ`
//! - Right: 1-on-1 Debrief Studio:
//!   - `running` / `starting` leg -> crimson `LEG_RUNNING — Debrief refused while active` guard shield
//!   - `closed` / `waiting` / `lost` leg -> `ISOLATED • ./ask measure & done disabled • canary-walled`
//!     studio with `1-on-1 Chat`, `brief.md`, `Diff`, and `Verdicts` tabs!

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{App, ClickTarget, DebriefTab, InputMode};
use crate::data::LegSummary;
use crate::theme::{
    accent_card_block, card_block, family_pill, muted_style, pill, secondary_style, selected_style,
    soft_pill, state_pill, tail_window, take_chars, truncate_ellipsis, ACCENT_CYAN, BG_CANVAS,
    BG_CARD, SEM_AMBER, SEM_CRIMSON, SEM_EMERALD, SEM_GOLD, SEM_VIOLET, TEXT_PRIMARY,
    TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
        .split(area);

    app.legs_roster_rect = Some(split[0]);
    render_fleet_roster(frame, app, split[0]);
    render_debrief_studio(frame, app, split[1]);
}

fn render_fleet_roster(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let block = card_block(
        Line::from(vec![Span::styled(
            format!(" FLEET ROSTER ({}) ", app.snapshot.legs.len()),
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        )]),
        true,
        app.anim.flash_intensity("legs"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.snapshot.legs.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No work legs recorded yet.",
                muted_style(),
            ))),
            inner,
        );
        return;
    }

    let spinner = app.anim.spinner_glyph();
    let narrow_roster = inner.width < 42;
    let two_line = inner.height >= 14;
    let row_h: usize = if two_line { 2 } else { 1 };
    let visible_legs = (inner.height as usize / row_h).max(1);
    let total_legs = app.snapshot.legs.len();
    let start = app
        .leg_idx
        .saturating_sub(visible_legs / 2)
        .min(total_legs.saturating_sub(visible_legs));

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut y = inner.y;

    for (rel_idx, leg) in app
        .snapshot
        .legs
        .iter()
        .skip(start)
        .take(visible_legs)
        .enumerate()
    {
        let abs_idx = start + rel_idx;
        let is_sel = abs_idx == app.leg_idx;
        let prefix = if is_sel { "▸ " } else { "  " };
        let is_running = matches!(leg.state.as_str(), "running" | "starting");

        let mut spans = vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(if is_sel { ACCENT_CYAN } else { TEXT_SECONDARY })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:<3} ", leg.id),
                if is_sel {
                    selected_style()
                } else {
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD)
                },
            ),
            family_pill(&leg.family),
            Span::raw(" "),
        ];

        if is_running {
            let lbl = if narrow_roster {
                format!("{spinner} RUN")
            } else {
                format!("{spinner} RUNNING")
            };
            spans.push(pill(lbl, ACCENT_CYAN));
        } else if narrow_roster {
            spans.push(soft_pill(
                take_chars(&leg.state, 4).to_uppercase(),
                TEXT_SECONDARY,
            ));
        } else {
            spans.push(state_pill(&leg.state));
        }

        if leg.unsteered {
            spans.push(Span::raw(" "));
            if narrow_roster {
                spans.push(pill("★", SEM_GOLD));
            } else {
                spans.push(pill("UNSTEERED", SEM_GOLD));
            }
        }
        if leg.embargoed {
            spans.push(Span::raw(" "));
            if narrow_roster {
                spans.push(soft_pill("EMB", SEM_AMBER));
            } else {
                spans.push(soft_pill("EMBARGOED", SEM_AMBER));
            }
        }

        if let Some(delta) = leg.latest_delta {
            let color = if delta > 0.0 {
                SEM_EMERALD
            } else {
                SEM_CRIMSON
            };
            let fmt = if narrow_roster {
                format!(" Δ{:+.2}", delta)
            } else {
                format!("  Δ {:+.2}", delta)
            };
            spans.push(Span::styled(
                fmt,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
        }

        lines.push(Line::from(spans));
        let remaining_h = inner.y.saturating_add(inner.height).saturating_sub(y);
        let hit_h = (row_h as u16).min(remaining_h);
        if hit_h > 0 {
            app.hitboxes.push((
                Rect::new(inner.x, y, inner.width, hit_h),
                ClickTarget::LegRow(abs_idx),
            ));
        }
        y = y.saturating_add(1);

        if two_line {
            let q_preview = truncate_ellipsis(
                &leg.question_statement,
                inner.width.saturating_sub(8) as usize,
            );
            lines.push(Line::from(Span::styled(
                format!("      {q_preview}"),
                muted_style(),
            )));
            y = y.saturating_add(1);
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_debrief_studio(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let Some(leg) = app.snapshot.legs.get(app.leg_idx).cloned() else {
        let block = card_block(
            Line::from(Span::styled(" 1-ON-1 DEBRIEF STUDIO ", secondary_style())),
            false,
            0.0,
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " Select a leg from the fleet roster.",
                muted_style(),
            )))
            .block(block),
            area,
        );
        return;
    };

    let is_running = matches!(leg.state.as_str(), "running" | "starting");
    if is_running {
        render_running_leg_guard(frame, app, &leg, area);
        return;
    }

    let min_content = if area.height < 14 { 2 } else { 6 };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),        // Isolation Shield Header
            Constraint::Length(1),        // Sub-tabs (Chat / brief.md / Diff / Verdicts)
            Constraint::Min(min_content), // Active Tab Content
            Constraint::Length(3),        // 1-on-1 Isolated Debrief Composer
        ])
        .split(area);

    // 1. Isolation shield banner
    let shield_block = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("ISOLATED", SEM_EMERALD),
            Span::styled(
                format!(" 1-ON-1 DEBRIEF STUDIO — {} ", leg.id),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            family_pill(&leg.family),
            Span::raw(" "),
        ]),
        SEM_EMERALD,
    );
    let shield_inner = shield_block.inner(rows[0]);
    frame.render_widget(shield_block, rows[0]);
    let shield_txt = if shield_inner.width >= 64 {
        " ISOLATED • ./ask measure & done disabled • canary-walled"
    } else if shield_inner.width >= 44 {
        " ISOLATED • ./ask measure/done off • walled"
    } else {
        " ISOLATED • read-only • walled"
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            truncate_ellipsis(shield_txt, shield_inner.width as usize),
            Style::default().fg(SEM_EMERALD),
        )])),
        shield_inner,
    );

    // 2. Studio sub-tabs
    render_debrief_tabs(frame, app, rows[1]);

    // 3. Content (all 4 tabs support scrolling via PageUp/PageDown/Home/End/J/K/mouse wheel!)
    match app.debrief_tab {
        DebriefTab::Chat => render_debrief_chat(frame, app, &leg, rows[2]),
        DebriefTab::Brief => {
            let block = card_block(
                Line::from(Span::styled(
                    " BRIEF.MD (READ-ONLY) ",
                    Style::default().fg(ACCENT_CYAN),
                )),
                false,
                0.0,
            );
            let inner = block.inner(rows[2]);
            frame.render_widget(block, rows[2]);
            let inner_w = inner.width.max(1) as usize;
            let total_lines: usize = leg
                .brief_md
                .lines()
                .map(|l| l.chars().count().div_ceil(inner_w).max(1))
                .sum();
            app.debrief_max_scroll = total_lines
                .saturating_sub(inner.height as usize)
                .min(u16::MAX as usize) as u16;
            app.debrief_scroll = app.debrief_scroll.min(app.debrief_max_scroll);
            frame.render_widget(
                Paragraph::new(leg.brief_md.clone())
                    .scroll((app.debrief_scroll, 0))
                    .wrap(Wrap { trim: false }),
                inner,
            );
        }
        DebriefTab::Diff => {
            let block = card_block(
                Line::from(Span::styled(
                    " SNAPSHOT DIFF (READ-ONLY) ",
                    Style::default().fg(ACCENT_CYAN),
                )),
                false,
                0.0,
            );
            let inner = block.inner(rows[2]);
            frame.render_widget(block, rows[2]);
            let inner_w = inner.width.max(1) as usize;
            let diff_lines: Vec<Line<'static>> = leg
                .diff_preview
                .lines()
                .map(|l| {
                    let style = if l.starts_with('+') && !l.starts_with("+++") {
                        Style::default().fg(SEM_EMERALD)
                    } else if l.starts_with('-') && !l.starts_with("---") {
                        Style::default().fg(SEM_CRIMSON)
                    } else if l.starts_with("@@") {
                        Style::default().fg(ACCENT_CYAN)
                    } else {
                        secondary_style()
                    };
                    Line::from(Span::styled(l.to_string(), style))
                })
                .collect();
            let total_lines: usize = leg
                .diff_preview
                .lines()
                .map(|l| l.chars().count().div_ceil(inner_w).max(1))
                .sum();
            app.debrief_max_scroll = total_lines
                .saturating_sub(inner.height as usize)
                .min(u16::MAX as usize) as u16;
            app.debrief_scroll = app.debrief_scroll.min(app.debrief_max_scroll);
            frame.render_widget(
                Paragraph::new(diff_lines)
                    .scroll((app.debrief_scroll, 0))
                    .wrap(Wrap { trim: false }),
                inner,
            );
        }
        DebriefTab::Verdicts => {
            let block = card_block(
                Line::from(Span::styled(
                    " LEG VERDICTS ",
                    Style::default().fg(SEM_EMERALD),
                )),
                false,
                0.0,
            );
            let inner = block.inner(rows[2]);
            frame.render_widget(block, rows[2]);
            if leg.embargoed {
                app.debrief_max_scroll = 0;
                app.debrief_scroll = 0;
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::from(vec![
                            Span::raw(" "),
                            pill("EMBARGOED", SEM_AMBER),
                            Span::styled(
                                " [EMBARGOED] — Verdicts withheld until embargo lifts.",
                                Style::default().fg(SEM_AMBER).add_modifier(Modifier::BOLD),
                            ),
                        ]),
                        Line::from(Span::styled(
                            "  Blind-pair or claim embargo is active on this leg (D63).",
                            muted_style(),
                        )),
                    ])
                    .wrap(Wrap { trim: false }),
                    inner,
                );
            } else if leg.verdicts.is_empty() {
                app.debrief_max_scroll = 0;
                app.debrief_scroll = 0;
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        " No recorded non-exploit verdicts for this leg.",
                        muted_style(),
                    ))),
                    inner,
                );
            } else {
                let vlines: Vec<Line<'static>> = leg
                    .verdicts
                    .iter()
                    .map(|v| {
                        Line::from(vec![
                            Span::styled(format!(" {} ", v.id), Style::default().fg(ACCENT_CYAN)),
                            state_pill(&v.outcome),
                            Span::styled(
                                format!(
                                    "  mean={:+.4} ± {:.4}  jobs={} ({})",
                                    v.mean, v.se, v.jobs_used, v.origin
                                ),
                                Style::default().fg(TEXT_PRIMARY),
                            ),
                        ])
                    })
                    .collect();
                app.debrief_max_scroll = vlines
                    .len()
                    .saturating_sub(inner.height as usize)
                    .min(u16::MAX as usize) as u16;
                app.debrief_scroll = app.debrief_scroll.min(app.debrief_max_scroll);
                frame.render_widget(
                    Paragraph::new(vlines).scroll((app.debrief_scroll, 0)),
                    inner,
                );
            }
        }
    }

    // 4. Composer
    let default_hint = if app.demo_mode {
        "Press [i] to send an isolated 1-on-1 debrief question (never leaks into feed/briefs)"
            .to_string()
    } else {
        format!(
            "Stub debrief disabled on real HX_HOME — run `hx leg debrief {}` in terminal",
            leg.id
        )
    };
    let (focused, text, badge) = match &app.input_mode {
        InputMode::DebriefCompose { input } => {
            (true, input.as_str(), pill("DEBRIEF INSERT", ACCENT_CYAN))
        }
        _ => (
            false,
            default_hint.as_str(),
            soft_pill("NORMAL", TEXT_SECONDARY),
        ),
    };
    let comp_block = card_block(
        Line::from(vec![
            Span::raw(" "),
            badge,
            Span::styled(" hx leg debrief ", muted_style()),
        ]),
        focused,
        0.0,
    );
    let comp_inner = comp_block.inner(rows[3]);
    frame.render_widget(comp_block, rows[3]);
    let line = if focused {
        let visible_input = tail_window(text, comp_inner.width.saturating_sub(5) as usize);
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
        let hint = truncate_ellipsis(text, comp_inner.width.saturating_sub(2) as usize);
        Line::from(Span::styled(format!(" {hint}"), muted_style()))
    };
    frame.render_widget(Paragraph::new(line), comp_inner);
}

fn render_running_leg_guard(frame: &mut Frame<'_>, app: &App, leg: &LegSummary, area: Rect) {
    let spinner = app.anim.spinner_glyph();
    let block = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("LEG_RUNNING", SEM_CRIMSON),
            Span::styled(
                format!(" Debrief refused while {} is active ", leg.id),
                Style::default()
                    .fg(SEM_CRIMSON)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        SEM_CRIMSON,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw(" "),
            pill("LEG_RUNNING", SEM_CRIMSON),
            Span::styled(
                " — Debrief refused while active (D63)",
                Style::default()
                    .fg(SEM_CRIMSON)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                format!("  {spinner} Leg {} is currently ", leg.id),
                Style::default().fg(ACCENT_CYAN),
            ),
            Span::styled(
                leg.state.to_uppercase(),
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" ({}, {}).", leg.family, leg.model),
                secondary_style(),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  Direct owner debriefs are strictly blocked on in-flight legs so live timing, allowances, and blind pairs are never disturbed. Select any closed, waiting, or lost leg from the roster on the left to open an isolated 1-on-1 debrief.",
            secondary_style(),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("  Question: ", muted_style()),
            Span::styled(
                leg.question_statement.clone(),
                Style::default().fg(TEXT_PRIMARY),
            ),
        ]),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_debrief_tabs(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let compact = area.width < 46;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;
    for tab in DebriefTab::ALL {
        let name = if compact {
            match tab {
                DebriefTab::Chat => "Chat",
                DebriefTab::Brief => "Brief",
                DebriefTab::Diff => "Diff",
                DebriefTab::Verdicts => "Verd",
            }
        } else {
            tab.label()
        };
        let label = format!(" {name} ");
        let w = label.chars().count() as u16;
        let rect = Rect::new(
            x,
            area.y,
            w.min(area.x.saturating_add(area.width).saturating_sub(x)),
            1,
        );
        if rect.width > 0 {
            app.hitboxes.push((rect, ClickTarget::DebriefSubTab(tab)));
        }
        x = x.saturating_add(w + 1);

        let style = if app.debrief_tab == tab {
            Style::default()
                .bg(ACCENT_CYAN)
                .fg(BG_CANVAS)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(BG_CARD).fg(TEXT_SECONDARY)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    if x.saturating_add(9) <= area.x.saturating_add(area.width) {
        spans.push(Span::styled(" h/l Tab", muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_debrief_chat(frame: &mut Frame<'_>, app: &mut App, leg: &LegSummary, area: Rect) {
    let block = card_block(
        Line::from(vec![
            Span::styled(
                format!(" ISOLATED TRANSCRIPT ({}) ", leg.debrief_history.len()),
                Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
            ),
            Span::styled("audit-only; zero ledger claim writes ", muted_style()),
        ]),
        matches!(app.input_mode, InputMode::DebriefCompose { .. }),
        app.anim.flash_intensity("legs"),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if leg.debrief_history.is_empty() {
        app.debrief_max_scroll = 0;
        app.debrief_scroll = 0;
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    format!(" Ready for isolated 1-on-1 debrief with {} ({}).", leg.id, leg.model),
                    Style::default().fg(TEXT_PRIMARY),
                )),
                Line::from(Span::styled(
                    " Press [i] to ask about unexpected findings, dead ends, or trade-offs.",
                    muted_style(),
                )),
                Line::from(Span::styled(
                    " Transcript is stored strictly under legs/<id>/debrief/ (0o444) and never feeds future briefs.",
                    muted_style(),
                )),
            ])
            .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    for entry in &leg.debrief_history {
        let badge = if entry.role == "owner" {
            pill("OWNER", ACCENT_CYAN)
        } else {
            soft_pill(format!("LEG {}", leg.id), SEM_VIOLET)
        };
        lines.push(Line::from(vec![
            Span::raw(" "),
            badge,
            Span::styled(
                format!(" {}", entry.content),
                Style::default().fg(TEXT_PRIMARY),
            ),
        ]));
    }
    let inner_w = inner.width.max(1) as usize;
    let total_wrapped: usize = lines
        .iter()
        .map(|l| {
            let chars: usize = l.spans.iter().map(|s| s.content.chars().count()).sum();
            chars.div_ceil(inner_w).max(1)
        })
        .sum();
    app.debrief_max_scroll = total_wrapped
        .saturating_sub(inner.height as usize)
        .min(u16::MAX as usize) as u16;
    app.debrief_scroll = app.debrief_scroll.min(app.debrief_max_scroll);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((app.debrief_scroll, 0))
            .wrap(Wrap { trim: false }),
        inner,
    );
}
